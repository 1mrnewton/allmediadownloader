//! What a manifest says about protection: clear, or DRM and whose.

use std::fmt;

use crate::xml::{Document, Node};

/// A DRM system, named from a `ContentProtection` element.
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
    /// `common encryption` for the generic `mp4protection` scheme, and
    /// otherwise the scheme as the manifest writes it.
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

/// What stands between a stream's bytes and playable media.
///
/// DASH has no counterpart to the ordinary AES-128 of HLS, so there are only
/// two answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protection {
    /// Nothing: no `ContentProtection` applies.
    Clear,
    /// The media is encrypted and the manifest gives no key to it. The
    /// stream cannot be downloaded.
    Drm(DrmSystem),
}

impl Protection {
    /// True for [`Protection::Drm`].
    pub fn is_drm(&self) -> bool {
        matches!(self, Self::Drm(_))
    }

    /// The more telling of two findings: a system with a name outranks one
    /// without, which outranks clear. Of two equals the first is kept.
    pub(crate) fn or(self, other: Self) -> Self {
        let rank = |protection: &Self| match protection {
            Self::Clear => 0,
            Self::Drm(DrmSystem::Other(_)) => 1,
            Self::Drm(_) => 2,
        };
        if rank(&other) > rank(&self) {
            other
        } else {
            self
        }
    }
}

/// What one `ContentProtection` element means. There is none that means
/// "clear": one that cannot be read still says the media is protected.
pub(crate) fn of_element(node: Node<'_, '_>) -> Protection {
    let scheme = node.attribute("schemeIdUri").unwrap_or("ContentProtection");
    Protection::Drm(match scheme.to_ascii_lowercase().as_str() {
        "urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2" => DrmSystem::FairPlay,
        "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed" => DrmSystem::Widevine,
        "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95" => DrmSystem::PlayReady,
        "urn:mpeg:dash:mp4protection:2011" => DrmSystem::Other("common encryption".to_owned()),
        // Copied to every representation it applies to, so not at any length.
        _ if scheme.len() > 256 => DrmSystem::Other("a system not named".to_owned()),
        _ => DrmSystem::Other(scheme.to_owned()),
    })
}

/// What the `ContentProtection` elements directly inside `node` say.
pub(crate) fn inside(node: Node<'_, '_>) -> Protection {
    node.all("ContentProtection")
        .fold(Protection::Clear, |found, element| {
            found.or(of_element(element))
        })
}

/// What all the `ContentProtection` elements of a manifest say, wherever they
/// stand.
pub(crate) fn anywhere_in(document: &Document<'_>) -> Protection {
    document
        .nodes()
        .filter(|node| node.is("ContentProtection"))
        .fold(Protection::Clear, |found, node| found.or(of_element(node)))
}
