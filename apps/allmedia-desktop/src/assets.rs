//! Icons compiled into the binary, so the app is a single file.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        /// Every icon, as (`icons/<name>.svg`, bytes).
        const ICONS: &[(&str, &[u8])] = &[
            $((
                concat!("icons/", $name, ".svg"),
                include_bytes!(concat!("../assets/icons/", $name, ".svg")),
            )),*
        ];
    };
}

icons!(
    "active",
    "all",
    "app",
    "archive",
    "audio",
    "check",
    "chevron-down",
    "chevron-right",
    "close",
    "copy",
    "document",
    "done",
    "download",
    "failed",
    "file",
    "folder",
    "image",
    "info",
    "limit",
    "link",
    "mark-done",
    "mark-down",
    "mark-failed",
    "mark-paused",
    "mark-queued",
    "mark-spinner",
    "mark-up",
    "mark-warning",
    "more",
    "open",
    "pause",
    "paused",
    "play",
    "plus",
    "queue",
    "retry",
    "schedule",
    "settings",
    "sort-down",
    "sort-up",
    "torrent",
    "upload",
    "video",
    "warning",
    "window-close",
    "window-maximise",
    "window-minimise",
    "window-restore",
);

/// Serves [`ICONS`] to gpui's `svg()` element.
pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}

/// The path of an icon, for `svg().path(...)`.
pub(crate) fn icon(name: &str) -> SharedString {
    format!("icons/{name}.svg").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads() {
        for (path, bytes) in ICONS {
            assert!(bytes.starts_with(b"<svg"), "{path}");
            assert!(Assets.load(path).ok().flatten().is_some());
        }
        assert!(Assets.load("icons/missing.svg").ok().flatten().is_none());
    }
}
