//! A framework for media extractors: code that turns a link to a page into
//! the media files behind it.
//!
//! Used by All Media Downloader, but has nothing app-specific in it:
//!
//! - [`Extractor`] is the contract every site implements, and [`Registry`]
//!   routes a link to the right one (following hand-offs between sites).
//! - [`Selector`] picks formats with a small selector language
//!   (`bv*+ba/b`, `b[res<=720]`); [`Preset`] covers common choices. It is
//!   pure logic, usable without any of the rest.
//! - [`html`] and [`util`] are the small parsing helpers most sites need.
//! - [`Generic`] handles direct media links and pages that use standard
//!   markup (Open Graph, JSON-LD, HTML5 `<video>`), and is the usual fallback.
//! - [`PatchSet`] holds site constants that change over time, so they can be
//!   updated without a rebuild.
//!
//! Extractors never get around DRM: protected media is reported as
//! [`ExtractError::Drm`]. [`Generic`] reads every stream manifest it finds
//! before offering it, and leaves out those that name a DRM system.

mod cx;
mod drm;
mod error;
mod extractor;
mod generic;
pub mod html;
pub mod manifest;
mod registry;
mod select;
pub mod util;

pub use cx::{DEFAULT_PAGE_LIMIT, ExtractCx, PatchSet};
pub use drm::PROTECTED_SERVICES;
pub use error::{Elsewhere, ExtractError};
pub use extractor::{BoxFuture, Extraction, Extractor, host_matches};
pub use generic::{Embed, Generic, from_page};
pub use registry::Registry;
pub use select::{DEFAULT_SELECTOR, Preset, Selection, Selector, SelectorError};

// So extractors and callers don't need their own copies.
pub use allmedia_types as types;
pub use url::Url;
