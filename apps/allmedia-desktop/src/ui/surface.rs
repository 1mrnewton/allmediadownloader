//! The two raised surfaces (§4.4): menus, tooltips and toasts on one level,
//! sheets and dialogs on the next. Everything else in the window is flat. And
//! how a panel leaves.

use std::time::Duration;

use gpui::{
    BoxShadow, Context, DismissEvent, Div, EventEmitter, FocusHandle, Hsla, Window, div, point,
    prelude::*, px,
};

use super::focus::FocusBack;
use crate::theme::{BORDER, MS_PANEL_OUT, ReduceMotion, SHADOW_DIALOG, SHADOW_MENU, Theme};

/// Level 1: menus, popovers, tooltips, toasts.
pub(crate) fn floating(radius: f32, t: &Theme) -> Div {
    surface(radius, SHADOW_MENU, t.shadow_menu, t)
}

/// Level 2: sheets and dialogs, over the scrim.
pub(crate) fn panel(radius: f32, t: &Theme) -> Div {
    surface(radius, SHADOW_DIALOG, t.shadow_dialog, t)
}

/// The end of a panel that was answered: its view emits [`DismissEvent`] when
/// it has faded out, drawn with a [`closing_cover`]. The caller has given the
/// focus back.
pub(crate) fn fade_out<T: EventEmitter<DismissEvent>>(
    panel: &FocusHandle,
    back: &FocusBack,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    cx.notify();
    if ReduceMotion::is_on(cx) {
        cx.emit(DismissEvent);
        return;
    }
    let (panel, back) = (panel.clone(), back.clone());
    cx.spawn_in(window, async move |view, cx| {
        let fade = Duration::from_millis(MS_PANEL_OUT);
        cx.background_executor().timer(fade).await;
        // The window may be gone by now.
        let _ = view.update_in(cx, |_, window, cx| {
            // Tab, or a press before the next frame, has moved it in here.
            if panel.contains_focused(window, cx) {
                back.give_back(window);
            }
            cx.emit(DismissEvent);
        });
    })
    .detach();
}

/// Lies over a panel that fades out, as the last child of its scrim, and takes
/// every press. The second half of a double click would give the focus to a
/// button of the panel again.
pub(crate) fn closing_cover() -> Div {
    div().absolute().inset_0().occlude()
}

fn surface(radius: f32, (down, softness): (f32, f32), shadow: Hsla, t: &Theme) -> Div {
    div()
        .rounded(px(radius))
        .bg(t.bg_raised)
        .border(px(BORDER))
        .border_color(t.border_raised)
        .shadow(vec![BoxShadow {
            color: shadow,
            offset: point(px(0.), px(down)),
            blur_radius: px(softness),
            spread_radius: px(0.),
        }])
}
