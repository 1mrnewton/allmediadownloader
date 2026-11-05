//! Colours, and the small widgets every screen shares.
//!
//! A dark, layered palette: the window is near-black, surfaces step up in
//! lightness, borders are faint white. One violet-to-blue gradient is the
//! accent; status colours are used only for status.

use gpui::{
    AnyElement, BoxShadow, Div, ElementId, Hsla, Rgba, SharedString, Stateful, Svg, div,
    linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgb, rgba, svg,
};

use crate::assets::icon as icon_path;

// ---- palette ---------------------------------------------------------------

/// The main content area.
pub(crate) fn bg() -> Rgba {
    rgb(0x0c0d10)
}
/// The sidebar. On macOS it's translucent over the window's blur.
pub(crate) fn sidebar() -> Rgba {
    if cfg!(target_os = "macos") {
        rgba(0x121318d0)
    } else {
        rgb(0x121318)
    }
}
/// Cards, fields, hovered rows.
pub(crate) fn surface() -> Rgba {
    rgb(0x15171c)
}
pub(crate) fn surface_hover() -> Rgba {
    rgb(0x1b1e24)
}
pub(crate) fn border() -> Rgba {
    rgba(0xffffff12)
}
pub(crate) fn border_strong() -> Rgba {
    rgba(0xffffff1f)
}
pub(crate) fn text() -> Rgba {
    rgb(0xf2f3f5)
}
pub(crate) fn text_secondary() -> Rgba {
    rgb(0xa3a7b1)
}
pub(crate) fn text_tertiary() -> Rgba {
    rgb(0x6c717d)
}
pub(crate) fn accent() -> Rgba {
    rgb(0x7a6cff)
}
pub(crate) fn accent_from() -> Rgba {
    rgb(0x8b5cff)
}
pub(crate) fn accent_to() -> Rgba {
    rgb(0x4f8cff)
}
pub(crate) fn success() -> Rgba {
    rgb(0x34d399)
}
pub(crate) fn warning() -> Rgba {
    rgb(0xf5b83d)
}
pub(crate) fn danger() -> Rgba {
    rgb(0xf87171)
}

pub(crate) fn placeholder() -> Hsla {
    Hsla::from(text_tertiary())
}
pub(crate) fn selection() -> Hsla {
    Hsla::from(accent()).opacity(0.35)
}

/// A colour at a lower opacity (tinted backgrounds, glows).
pub(crate) fn alpha(color: Rgba, opacity: f32) -> Hsla {
    Hsla::from(color).opacity(opacity)
}

pub(crate) fn accent_gradient() -> gpui::Background {
    linear_gradient(
        135.,
        linear_color_stop(accent_from(), 0.),
        linear_color_stop(accent_to(), 1.),
    )
}

/// A soft coloured glow under accent elements.
pub(crate) fn glow(color: Rgba, strength: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: alpha(color, strength),
        offset: point(px(0.), px(4.)),
        blur_radius: px(18.),
        spread_radius: px(-4.),
    }]
}

// ---- widgets ---------------------------------------------------------------

/// An icon from `assets/icons`, tinted with `color`.
pub(crate) fn icon(name: &str, size: f32, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(icon_path(name))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// The prominent gradient button.
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h(px(44.))
        .px_5()
        .rounded_xl()
        .bg(accent_gradient())
        .shadow(glow(accent(), 0.55))
        .text_color(gpui::white())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.opacity(0.92))
        .active(|s| s.opacity(0.8))
        .child(icon(icon_name, 16., gpui::white()))
        .child(label.into())
}

/// A quiet button with an icon and a label (toolbar actions).
pub(crate) fn ghost_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .h(px(32.))
        .px_3()
        .rounded_lg()
        .border_1()
        .border_color(border())
        .text_sm()
        .text_color(text_secondary())
        .cursor_pointer()
        .hover(|s| s.bg(surface_hover()).text_color(text()))
        .active(|s| s.opacity(0.8))
        .child(icon(icon_name, 14., text_secondary()))
        .child(label.into())
}

/// A square icon-only button (row actions). `color` tints the icon.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    color: impl Into<Hsla>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(30.))
        .rounded_lg()
        .cursor_pointer()
        .hover(|s| s.bg(border_strong()))
        .active(|s| s.opacity(0.7))
        .child(icon(icon_name, 15., color))
}

/// A thin rounded progress bar. `fraction` is 0.0..=1.0; `None` draws an
/// empty track (size unknown).
pub(crate) fn progress_bar(fraction: Option<f32>, fill: Option<Rgba>) -> Div {
    let track = div()
        .h(px(4.))
        .w_full()
        .rounded_full()
        .bg(rgba(0xffffff10))
        .overflow_hidden();
    let Some(f) = fraction else {
        return track;
    };
    let bar = div().h_full().w(relative(f.clamp(0.0, 1.0))).rounded_full();
    track.child(match fill {
        Some(color) => bar.bg(color),
        None => bar.bg(accent_gradient()),
    })
}

/// A small coloured dot (status, legend).
pub(crate) fn dot(color: Rgba) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(color)
}

// ---- file kinds ------------------------------------------------------------

/// What a file is, from its extension; picks the tile's icon and colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    Video,
    Audio,
    Image,
    Archive,
    Document,
    App,
    Other,
}

impl FileKind {
    pub(crate) fn from_name(name: &str) -> Self {
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ts" | "flv" => Self::Video,
            "mp3" | "m4a" | "aac" | "opus" | "ogg" | "flac" | "wav" => Self::Audio,
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "avif" | "svg" => Self::Image,
            "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" => Self::Archive,
            "pdf" | "doc" | "docx" | "txt" | "epub" | "xls" | "xlsx" | "ppt" | "pptx" | "md" => {
                Self::Document
            }
            "dmg" | "pkg" | "exe" | "msi" | "deb" | "rpm" | "appimage" | "apk" | "iso" => Self::App,
            _ => Self::Other,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Image => "image",
            Self::Archive => "archive",
            Self::Document => "document",
            Self::App => "app",
            Self::Other => "file",
        }
    }

    fn color(self) -> Rgba {
        match self {
            Self::Video => rgb(0xa78bfa),
            Self::Audio => rgb(0xf472b6),
            Self::Image => rgb(0x2dd4bf),
            Self::Archive => rgb(0xfbbf24),
            Self::Document => rgb(0x60a5fa),
            Self::App => rgb(0x34d399),
            Self::Other => rgb(0x9ca3af),
        }
    }
}

/// The rounded, tinted square with a file-type icon at the start of a row.
pub(crate) fn file_tile(kind: FileKind) -> AnyElement {
    let color = kind.color();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(40.))
        .rounded_xl()
        .bg(alpha(color, 0.12))
        .border_1()
        .border_color(alpha(color, 0.18))
        .child(icon(kind.icon(), 19., color))
        .into_any_element()
}

/// Single-line text that ends in "…" when it doesn't fit.
///
/// gpui 0.2.2's `truncate()` (no-wrap + ellipsis) caches the first, unbounded
/// measurement and never truncates. Wrapping text clamped to one line is
/// re-measured at the real width, so the ellipsis works.
pub(crate) trait OneLine: Styled + Sized {
    fn one_line(self) -> Self {
        self.text_ellipsis().line_clamp(1)
    }
}

impl<T: Styled> OneLine for T {}

#[cfg(test)]
mod tests {
    use super::FileKind;

    #[test]
    fn kinds_from_names() {
        assert_eq!(FileKind::from_name("clip.MP4"), FileKind::Video);
        assert_eq!(FileKind::from_name("song.m4a"), FileKind::Audio);
        assert_eq!(FileKind::from_name("rustc-src.tar.xz"), FileKind::Archive);
        assert_eq!(FileKind::from_name("README"), FileKind::Other);
    }
}
