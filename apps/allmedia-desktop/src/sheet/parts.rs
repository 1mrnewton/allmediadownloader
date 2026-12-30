//! The pieces the sheet is drawn from that `ui` has none of: why a row can't
//! be chosen, the button that opens the formats table, and the picture.

use gpui::{
    App, ClickEvent, Div, FocusHandle, Hsla, ImgResourceLoader, IntoElement, KeyDownEvent,
    ObjectFit, RenderImage, Resource, SharedString, Stateful, Window, div, img, prelude::*, px,
};
use std::sync::Arc;

use super::offer::{Picture, Reason};
use crate::{
    theme::{
        CONTROL_SM, R_MD, R_SM, Ring, SP_4, SP_8, TEXT_SM, TEXT_SM_STRONG, THUMB, TextExt, Theme,
        focus_ring,
    },
    ui::{TagKind, mark, shows_ring, tag},
};

/// The hover group of the button over the formats table.
const DISCLOSURE: &str = "disclosure";

/// Why a row can't be chosen, in place of its facts.
pub(super) fn reason(reason: &Reason, t: &Theme) -> Div {
    match reason {
        Reason::NeedsFfmpeg => tag(TagKind::Warning, "Needs ffmpeg", t),
        Reason::Protected => tag(TagKind::Danger, "DRM-protected", t),
        Reason::Other(text) => div()
            .flex_none()
            .text(TEXT_SM)
            .text_color(t.text_disabled)
            .whitespace_nowrap()
            .child(text.clone()),
    }
}

/// The quiet button that opens and closes a part of the sheet, with a 12 px
/// chevron that says which it is.
pub(super) fn disclosure(
    id: &'static str,
    label: SharedString,
    open: bool,
    focus: &FocusHandle,
    press: impl Fn(&mut Window, &mut App) + Clone + 'static,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::of(cx);
    let (hover, pressed) = (t.fill_hover, t.fill_pressed);
    // A text takes no colour from a hover style in gpui, so both looks are
    // here, one over the other, and one of them is seen.
    let look = |ink: Hsla| {
        let chevron = if open {
            "chevron-down"
        } else {
            "chevron-right"
        };
        div()
            .flex()
            .items_center()
            .gap(px(SP_4))
            .text_color(ink)
            .child(mark(chevron, ink))
            .child(label.clone())
    };
    let click = press.clone();
    div()
        .id(id)
        .group(DISCLOSURE)
        .track_focus(focus)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(px(CONTROL_SM))
        .px(px(SP_8))
        .rounded(px(R_MD))
        .text(TEXT_SM_STRONG)
        .whitespace_nowrap()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .on_click(move |event: &ClickEvent, window, cx| {
            // gpui's keyboard click comes when the key goes up again.
            if !event.is_keyboard() {
                click(window, cx);
            }
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "space" && !event.keystroke.modifiers.modified() {
                cx.stop_propagation();
                if !event.is_held {
                    press(window, cx);
                }
            }
        })
        .child(look(t.text_secondary).group_hover(DISCLOSURE, |s| s.invisible()))
        .child(
            look(t.text_primary)
                .absolute()
                .inset_0()
                .px(px(SP_8))
                .invisible()
                .group_hover(DISCLOSURE, |s| s.visible()),
        )
        .when(shows_ring(focus, window, cx), |b| {
            b.child(focus_ring(Ring::Outside, R_MD, cx))
        })
}

/// The picture in the header, once it is there. While it loads, and when it
/// can't be read, it takes no room.
pub(super) fn thumbnail(
    picture: &Picture,
    t: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> Option<impl IntoElement + use<>> {
    let (width, height) = THUMB;
    let image: Arc<RenderImage> = match picture {
        Picture::Bytes(image) => image.clone().use_render_image(window, cx)?,
        Picture::File(path) => {
            let file = Resource::Path(path.as_path().into());
            window.use_asset::<ImgResourceLoader>(&file, cx)?.ok()?
        }
    };
    // gpui rounds the picture before it is cut to its frame, which leaves the
    // corners of a taller or wider one square. A frame in the colour of the
    // sheet, just outside, covers them.
    let corners = div()
        .absolute()
        .inset(px(-R_SM))
        .border(px(R_SM))
        .rounded(px(R_SM + R_SM))
        .border_color(t.bg_raised);
    Some(
        div()
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(height))
            .child(
                div()
                    .size_full()
                    .overflow_hidden()
                    .child(img(image).size_full().object_fit(ObjectFit::Cover)),
            )
            .child(corners),
    )
}
