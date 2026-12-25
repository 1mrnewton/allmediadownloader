//! Keys, and what they say about a playlist: clear, ordinary AES-128 with an
//! openly served key, or DRM.

use std::fmt;

use url::Url;

use crate::attributes::{AttributeList, hex_digits};
use crate::error::HlsError;

/// How a key encrypts the segments it applies to (the `METHOD` attribute).
///
/// `METHOD=NONE` has no entry here: it ends encryption, so no key is kept
/// for it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyMethod {
    /// `AES-128`: each whole segment is encrypted with AES-128 in CBC mode.
    Aes128,
    /// `SAMPLE-AES`: single media samples are encrypted.
    SampleAes,
    /// `SAMPLE-AES-CTR`: single media samples are encrypted in counter mode.
    SampleAesCtr,
    /// Any other method, as written.
    Other(String),
}

impl KeyMethod {
    pub(crate) fn from_text(text: &str) -> Self {
        match text {
            "AES-128" => Self::Aes128,
            "SAMPLE-AES" => Self::SampleAes,
            "SAMPLE-AES-CTR" => Self::SampleAesCtr,
            other => Self::Other(other.to_owned()),
        }
    }

    /// The method as a playlist writes it.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Aes128 => "AES-128",
            Self::SampleAes => "SAMPLE-AES",
            Self::SampleAesCtr => "SAMPLE-AES-CTR",
            Self::Other(text) => text,
        }
    }
}

/// One `EXT-X-KEY` or `EXT-X-SESSION-KEY`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Key {
    /// How the segments are encrypted.
    pub method: KeyMethod,
    /// Where the key is, resolved against the playlist's URL. For a DRM
    /// system this is that system's own kind of link (`skd://...`, a `data:`
    /// link) and not something to download.
    pub uri: Option<Url>,
    /// The initialization vector, when the playlist gives one. See
    /// [`default_iv`] for when it does not.
    pub iv: Option<[u8; 16]>,
    /// The `KEYFORMAT`, when it is not the default one. `None` means
    /// `identity`: the link serves the 16 key bytes themselves.
    pub key_format: Option<String>,
    /// The `KEYFORMATVERSIONS` attribute, as written.
    pub key_format_versions: Option<String>,
}

/// A DRM system, named from a key's format or link.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DrmSystem {
    /// Apple FairPlay Streaming.
    FairPlay,
    /// Google Widevine.
    Widevine,
    /// Microsoft PlayReady.
    PlayReady,
    /// Protected in a way that names none of the systems above. The text is
    /// the key format when there is one, and otherwise the method (for
    /// example `SAMPLE-AES`).
    Other(String),
}

impl fmt::Display for DrmSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FairPlay => "FairPlay",
            Self::Widevine => "Widevine",
            Self::PlayReady => "PlayReady",
            Self::Other(name) => name,
        })
    }
}

/// What stands between a playlist's bytes and playable media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protection {
    /// Nothing: the segments are not encrypted.
    Clear,
    /// Ordinary HLS encryption: AES-128 with a key any player downloads from
    /// the link in the playlist. Decrypting it is part of playing the stream.
    Aes128,
    /// A DRM system holds the key. The stream cannot be downloaded.
    Drm(DrmSystem),
}

impl Protection {
    /// True for [`Protection::Drm`].
    pub fn is_drm(&self) -> bool {
        matches!(self, Self::Drm(_))
    }

    /// The stronger of two findings. DRM outranks AES-128, which outranks
    /// clear; of two DRM findings the first is kept.
    pub(crate) fn or(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Drm(_), _) => self,
            (_, Self::Drm(_)) => other,
            (Self::Aes128, _) => self,
            _ => other,
        }
    }
}

impl Key {
    /// What this key means for the segments it applies to.
    ///
    /// Only `AES-128` with the default key format is ordinary encryption.
    /// A key format or link of a DRM system, sample encryption, a method this
    /// crate does not know and a key format it does not know are all
    /// reported as DRM: none of them hands out the key openly.
    pub fn protection(&self) -> Protection {
        if let Some(system) = self.named_system() {
            return Protection::Drm(system);
        }
        match (&self.method, &self.key_format) {
            (KeyMethod::Aes128, None) => Protection::Aes128,
            (_, Some(format)) => Protection::Drm(DrmSystem::Other(format.clone())),
            (method, None) => Protection::Drm(DrmSystem::Other(method.as_str().to_owned())),
        }
    }

    /// The DRM system the key format or the link's scheme names, if any.
    fn named_system(&self) -> Option<DrmSystem> {
        let by_format = self.key_format.as_deref().and_then(system_of_key_format);
        by_format.or_else(|| {
            // FairPlay key links use their own scheme, also in playlists that
            // leave the key format out.
            (self.uri.as_ref()?.scheme() == "skd").then_some(DrmSystem::FairPlay)
        })
    }
}

/// Key formats that name a DRM system: the reverse-domain names the vendors
/// use and the system identifiers shared with other streaming formats.
fn system_of_key_format(format: &str) -> Option<DrmSystem> {
    match format.trim().to_ascii_lowercase().as_str() {
        "com.apple.streamingkeydelivery" | "urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2" => {
            Some(DrmSystem::FairPlay)
        }
        "com.widevine" | "com.widevine.alpha" | "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed" => {
            Some(DrmSystem::Widevine)
        }
        "com.microsoft.playready" | "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95" => {
            Some(DrmSystem::PlayReady)
        }
        _ => None,
    }
}

/// The initialization vector of a segment whose key gives none: the
/// segment's media sequence number as a 128-bit big-endian number
/// (RFC 8216, section 5.2).
pub fn default_iv(sequence: u64) -> [u8; 16] {
    u128::from(sequence).to_be_bytes()
}

/// Reads an `IV` value: `0x` and up to 32 hexadecimal digits. Fewer digits
/// are the same number with zeros in front.
fn read_iv(text: &str) -> Option<[u8; 16]> {
    let digits = hex_digits(text)?;
    if digits.len() > 32 {
        return None;
    }
    u128::from_str_radix(digits, 16).ok().map(u128::to_be_bytes)
}

/// Reads the attributes of an `EXT-X-KEY` or `EXT-X-SESSION-KEY` tag.
/// `Ok(None)` is `METHOD=NONE`: no key.
///
/// An ordinary AES-128 key is used to decrypt, so its link and IV must be
/// readable. A DRM key is only reported, so what cannot be read is left out.
pub(crate) fn read_key(
    attributes: &AttributeList<'_>,
    base: &Url,
    line: usize,
    tag: &'static str,
) -> Result<Option<Key>, HlsError> {
    let invalid = |reason| HlsError::InvalidTag { line, tag, reason };

    let method = attributes
        .text("METHOD")
        .filter(|method| !method.is_empty());
    let method = method.ok_or_else(|| invalid("METHOD is missing"))?;
    if method == "NONE" {
        return Ok(None);
    }

    let link = attributes.text("URI").filter(|link| !link.is_empty());
    let iv = attributes.text("IV").map(read_iv);
    let key_format = attributes.text("KEYFORMAT").map(str::trim);
    let key = Key {
        method: KeyMethod::from_text(method),
        uri: link.and_then(|link| base.join(link).ok()),
        iv: iv.flatten(),
        key_format: key_format
            .filter(|format| !format.is_empty() && *format != "identity")
            .map(str::to_owned),
        key_format_versions: attributes.text("KEYFORMATVERSIONS").map(str::to_owned),
    };

    if key.protection() == Protection::Aes128 {
        if link.is_none() {
            return Err(invalid("an AES-128 key needs a URI"));
        }
        if key.uri.is_none() {
            return Err(HlsError::InvalidUri { line });
        }
        if iv == Some(None) {
            return Err(invalid("IV is not a 128-bit hexadecimal number"));
        }
    }
    Ok(Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(method: &str, format: Option<&str>, uri: Option<&str>) -> Key {
        Key {
            method: KeyMethod::from_text(method),
            uri: uri.map(|link| Url::parse(link).unwrap()),
            iv: None,
            key_format: format.map(str::to_owned),
            key_format_versions: None,
        }
    }

    #[test]
    fn aes_128_with_the_default_format_is_ordinary_encryption() {
        let key = key("AES-128", None, Some("https://keys.test/k1"));
        assert_eq!(key.protection(), Protection::Aes128);
        assert!(!key.protection().is_drm());
    }

    #[test]
    fn each_drm_key_format_names_its_system() {
        let cases = [
            ("com.apple.streamingkeydelivery", DrmSystem::FairPlay),
            (
                "urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2",
                DrmSystem::FairPlay,
            ),
            ("com.widevine", DrmSystem::Widevine),
            ("com.widevine.alpha", DrmSystem::Widevine),
            (
                "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed",
                DrmSystem::Widevine,
            ),
            (
                "URN:UUID:EDEF8BA9-79D6-4ACE-A3C8-27DCD51D21ED",
                DrmSystem::Widevine,
            ),
            ("com.microsoft.playready", DrmSystem::PlayReady),
            (
                "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95",
                DrmSystem::PlayReady,
            ),
        ];
        for (format, system) in cases {
            for method in ["SAMPLE-AES", "SAMPLE-AES-CTR", "AES-128"] {
                let key = key(method, Some(format), None);
                assert_eq!(
                    key.protection(),
                    Protection::Drm(system.clone()),
                    "{method} {format}"
                );
            }
        }
    }

    #[test]
    fn a_fairplay_link_names_fairplay_without_a_key_format() {
        let key = key("SAMPLE-AES", None, Some("skd://key-server.test/asset-1"));
        assert_eq!(key.protection(), Protection::Drm(DrmSystem::FairPlay));
    }

    #[test]
    fn sample_encryption_alone_is_drm_named_by_its_method() {
        for method in ["SAMPLE-AES", "SAMPLE-AES-CTR", "SAMPLE-AES-CENC"] {
            let key = key(method, None, Some("https://keys.test/k"));
            assert_eq!(
                key.protection(),
                Protection::Drm(DrmSystem::Other(method.to_owned()))
            );
        }
    }

    #[test]
    fn an_unknown_key_format_is_drm_named_by_the_format() {
        let key = key(
            "AES-128",
            Some("com.example.vault"),
            Some("https://keys.test/k"),
        );
        assert_eq!(
            key.protection(),
            Protection::Drm(DrmSystem::Other("com.example.vault".to_owned()))
        );
    }

    #[test]
    fn systems_have_plain_names() {
        assert_eq!(DrmSystem::FairPlay.to_string(), "FairPlay");
        assert_eq!(DrmSystem::Widevine.to_string(), "Widevine");
        assert_eq!(DrmSystem::PlayReady.to_string(), "PlayReady");
        assert_eq!(
            DrmSystem::Other("SAMPLE-AES".to_owned()).to_string(),
            "SAMPLE-AES"
        );
    }

    #[test]
    fn the_stronger_finding_wins() {
        let drm = || Protection::Drm(DrmSystem::Widevine);
        assert_eq!(Protection::Clear.or(Protection::Clear), Protection::Clear);
        assert_eq!(Protection::Clear.or(Protection::Aes128), Protection::Aes128);
        assert_eq!(Protection::Aes128.or(Protection::Clear), Protection::Aes128);
        assert_eq!(Protection::Aes128.or(drm()), drm());
        assert_eq!(drm().or(Protection::Aes128), drm());
        assert_eq!(
            drm().or(Protection::Drm(DrmSystem::FairPlay)),
            drm(),
            "the first is kept"
        );
    }

    #[test]
    fn the_default_iv_is_the_sequence_number_big_endian() {
        assert_eq!(default_iv(0), [0; 16]);
        assert_eq!(
            default_iv(1),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        );
        assert_eq!(
            default_iv(0x0102_0304_0506_0708),
            [0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert_eq!(default_iv(u64::MAX)[..8], [0; 8]);
        assert_eq!(default_iv(u64::MAX)[8..], [0xff; 8]);
    }

    #[test]
    fn methods_round_trip_as_text() {
        for method in ["AES-128", "SAMPLE-AES", "SAMPLE-AES-CTR", "ISO-23001-7"] {
            assert_eq!(KeyMethod::from_text(method).as_str(), method);
        }
    }

    fn read(text: &str) -> Result<Option<Key>, HlsError> {
        let base = Url::parse("https://media.test/live/index.m3u8").unwrap();
        read_key(&AttributeList::parse(text), &base, 4, "EXT-X-KEY")
    }

    fn invalid(reason: &'static str) -> HlsError {
        HlsError::InvalidTag {
            line: 4,
            tag: "EXT-X-KEY",
            reason,
        }
    }

    #[test]
    fn method_none_is_no_key() {
        assert_eq!(read("METHOD=NONE"), Ok(None));
    }

    #[test]
    fn an_aes_128_key_with_a_relative_link_and_an_iv() {
        let key =
            read(r#"METHOD=AES-128,URI="keys/k1.bin?t=5",IV=0x000102030405060708090A0B0C0D0E0F"#)
                .unwrap()
                .unwrap();
        assert_eq!(key.method, KeyMethod::Aes128);
        assert_eq!(
            key.uri.unwrap().as_str(),
            "https://media.test/live/keys/k1.bin?t=5"
        );
        assert_eq!(
            key.iv,
            Some([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15])
        );
        assert_eq!(key.key_format, None);
    }

    #[test]
    fn the_identity_key_format_is_the_default() {
        let key = read(r#"METHOD=AES-128,URI="k",KEYFORMAT="identity",KEYFORMATVERSIONS="1""#)
            .unwrap()
            .unwrap();
        assert_eq!(key.key_format, None);
        assert_eq!(key.key_format_versions.as_deref(), Some("1"));
        assert_eq!(key.protection(), Protection::Aes128);
    }

    #[test]
    fn a_short_iv_is_padded_in_front() {
        let key = read(r#"METHOD=AES-128,URI="k",IV=0X1ff"#).unwrap().unwrap();
        assert_eq!(
            key.iv,
            Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff])
        );
    }

    #[test]
    fn a_key_without_a_method_is_refused() {
        assert_eq!(read(r#"URI="k""#), Err(invalid("METHOD is missing")));
        assert_eq!(
            read(r#"METHOD=,URI="k""#),
            Err(invalid("METHOD is missing"))
        );
    }

    #[test]
    fn an_aes_128_key_without_a_link_is_refused() {
        assert_eq!(
            read("METHOD=AES-128"),
            Err(invalid("an AES-128 key needs a URI"))
        );
        assert_eq!(
            read(r#"METHOD=AES-128,URI="""#),
            Err(invalid("an AES-128 key needs a URI"))
        );
    }

    #[test]
    fn an_aes_128_key_whose_link_does_not_resolve_is_refused() {
        assert_eq!(
            read(r#"METHOD=AES-128,URI="https://[broken/k""#),
            Err(HlsError::InvalidUri { line: 4 })
        );
    }

    #[test]
    fn an_aes_128_key_with_a_bad_iv_is_refused() {
        let bad = invalid("IV is not a 128-bit hexadecimal number");
        for iv in [
            "12345",
            "0x",
            "0xGG",
            "0x000102030405060708090A0B0C0D0E0F00",
            "\"\"",
        ] {
            assert_eq!(
                read(&format!(r#"METHOD=AES-128,URI="k",IV={iv}"#)),
                Err(bad.clone()),
                "{iv}"
            );
        }
    }

    #[test]
    fn a_drm_key_is_kept_with_whatever_can_be_read() {
        let key = read(
            r#"METHOD=SAMPLE-AES,URI="skd://vault.test/asset?id=9",KEYFORMAT="com.apple.streamingkeydelivery",KEYFORMATVERSIONS="1",IV=nonsense"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(key.method, KeyMethod::SampleAes);
        assert_eq!(
            key.uri.as_ref().map(Url::as_str),
            Some("skd://vault.test/asset?id=9")
        );
        assert_eq!(key.iv, None);
        assert_eq!(
            key.key_format.as_deref(),
            Some("com.apple.streamingkeydelivery")
        );
        assert_eq!(key.protection(), Protection::Drm(DrmSystem::FairPlay));

        let key = read(
            r#"METHOD=SAMPLE-AES-CTR,KEYFORMAT="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed""#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(key.uri, None);
        assert_eq!(key.protection(), Protection::Drm(DrmSystem::Widevine));
    }
}
