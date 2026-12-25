//! Keys, and what they say about a playlist: clear, ordinary AES-128 with an
//! openly served key, or DRM.

use std::fmt;

use url::Url;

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
}
