//! The two raised surfaces (§4.4): menus, tooltips and toasts on one level,
//! sheets and dialogs on the next. Everything else in the window is flat.

use gpui::{BoxShadow, Div, Hsla, div, point, prelude::*, px};

use crate::theme::{BORDER, SHADOW_DIALOG, SHADOW_MENU, Theme};

/// Level 1: menus, popovers, tooltips, toasts.
pub(super) fn floating(radius: f32, t: &Theme) -> Div {
    surface(radius, SHADOW_MENU, t.shadow_menu, t)
}

/// Level 2: sheets and dialogs, over the scrim.
pub(super) fn panel(radius: f32, t: &Theme) -> Div {
    surface(radius, SHADOW_DIALOG, t.shadow_dialog, t)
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
