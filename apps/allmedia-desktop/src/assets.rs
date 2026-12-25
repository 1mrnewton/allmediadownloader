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
///
/// gpui draws nothing for a path that doesn't exist, so a debug build stops
/// here on a name that isn't in the set.
pub(crate) fn icon(name: &str) -> SharedString {
    let path = format!("icons/{name}.svg");
    debug_assert!(ICONS.iter().any(|(p, _)| *p == path), "no icon {name:?}");
    path.into()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::*;

    fn crate_dir(sub: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(sub)
    }

    /// The names in `icons!`, without folder and extension.
    fn listed() -> BTreeSet<String> {
        ICONS
            .iter()
            .map(|(path, _)| {
                let name = path.strip_prefix("icons/").unwrap();
                name.strip_suffix(".svg").unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn every_icon_loads() {
        for (path, bytes) in ICONS {
            assert!(bytes.starts_with(b"<svg"), "{path}");
            assert!(Assets.load(path).ok().flatten().is_some());
        }
        assert!(Assets.load("icons/missing.svg").ok().flatten().is_none());
    }

    #[test]
    fn folder_and_list_agree() {
        let mut files = BTreeSet::new();
        for entry in std::fs::read_dir(crate_dir("assets/icons")).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            // Finder and editors leave dot files behind.
            if file.starts_with('.') {
                continue;
            }
            let name = file.strip_suffix(".svg");
            files.insert(name.unwrap_or_else(|| panic!("not an SVG: {file}")).into());
        }
        assert_eq!(files, listed());
        assert_eq!(ICONS.len(), listed().len(), "a name is listed twice");
    }

    /// The values of every `name="value"` attribute called `name`.
    fn attributes<'a>(svg: &'a str, name: &str) -> Vec<&'a str> {
        svg.split(&format!(" {name}=\""))
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .collect()
    }

    /// Checks the rules both sets share and returns the stroke widths used.
    fn check_drawing<'a>(path: &str, svg: &'a str, view_box: &str) -> Vec<&'a str> {
        assert_eq!(attributes(svg, "viewBox"), [view_box], "{path}");
        assert!(!svg.contains("round\""), "{path}: round caps or joins");
        // These could hide a width or a colour from the checks below.
        for banned in ["style", "transform", "class", "opacity"] {
            assert!(attributes(svg, banned).is_empty(), "{path}: {banned}");
        }
        for paint in ["fill", "stroke"] {
            for color in attributes(svg, paint) {
                assert!(matches!(color, "#000" | "none"), "{path}: {paint} {color}");
            }
        }
        attributes(svg, "stroke-width")
    }

    #[test]
    fn drawings_follow_the_style() {
        for (path, bytes) in ICONS {
            let svg = std::str::from_utf8(bytes).unwrap();
            if path.starts_with("icons/mark-") {
                let widths = check_drawing(path, svg, "0 0 12 12");
                assert!(
                    widths.iter().all(|w| matches!(*w, "1.5" | "2")),
                    "{path}: {widths:?}"
                );
            } else {
                let widths = check_drawing(path, svg, "0 0 16 16");
                assert_eq!(widths, ["1.5"], "{path}: one width, set once");
            }
        }
    }

    /// Every `.rs` file under `dir`.
    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }

    /// The names passed as a literal first argument to an `icon(..)` call.
    fn names_in_calls(source: &str) -> Vec<&str> {
        source
            .match_indices("icon(")
            .filter(|(at, _)| {
                // Not the tail of a longer name such as `file_icon(`.
                let before = source[..*at].chars().next_back();
                !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
            .filter_map(|(at, call)| {
                let argument = source[at + call.len()..].trim_start();
                argument.strip_prefix('"')?.split('"').next()
            })
            .collect()
    }

    #[test]
    fn finds_names_in_calls() {
        let source = "a(theme::icon(\n    \"play\", 16.)); icon(\"done\"); \
                      file_icon(\"no\"); icon(name); fn icon(name: &str)";
        assert_eq!(names_in_calls(source), ["play", "done"]);
    }

    #[test]
    fn every_name_used_exists() {
        let mut files = Vec::new();
        sources(&crate_dir("src"), &mut files);
        // This file's tests hold made-up calls.
        files.retain(|path| !path.ends_with("src/assets.rs"));
        assert!(!files.is_empty());

        let listed = listed();
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            for name in names_in_calls(&source) {
                assert!(
                    listed.contains(name),
                    "{}: no icon {name:?}",
                    path.display()
                );
            }
        }
    }
}
