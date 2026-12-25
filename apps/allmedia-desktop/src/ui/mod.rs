//! Small widgets every region of the window shares. They take every colour
//! and size from the theme.

#[allow(dead_code)] // Tags and counts are for the format sheet and the details pane.
mod badge;
mod banner;
mod bar;
mod button;
#[allow(dead_code)] // The checkbox is in dialogs; the rest is for the format sheet and settings.
mod choice;
mod dialog;
mod field;
mod fitted;
mod focus;
mod highlight;
mod icon;
mod menu;
mod motion;
mod popup;
mod scrollbar;
#[allow(dead_code)] // For the format sheet and the settings.
mod select;
mod surface;
mod toast;
mod tooltip;

pub(crate) use {
    banner::{Banner, BannerKind},
    bar::{BarFill, mark_bar, segment_bar, working_bar},
    button::{Button, ButtonKind, ButtonSize, IconButton, hover_label, primary_button},
    dialog::{Dialog, DialogEvent, DialogText},
    field::{Field, FieldEvent, FieldLook, path_field},
    fitted::{fitted_line, path_line},
    focus::{
        DIALOG, MENU, cycle_focus, is_keyboard_nav, is_press, keyboard_root, shows_ring,
        tab_direction,
    },
    highlight::{Typed, named_item, next_item, typed_letter},
    icon::{icon, mark},
    menu::{Menu, MenuEntry, MenuItem, menu_at, menu_below},
    motion::{Motion, Stage},
    scrollbar::Scrollbar,
    surface::{floating, panel},
    toast::{Toast, ToastKind, Toasts},
    tooltip::{TooltipExt, cut_text},
};

// For the format sheet, the settings and the details pane; until then only the
// gallery (`examples/widgets.rs`) shows them.
#[allow(unused_imports)]
pub(crate) use {
    badge::{TagKind, count, state_dot, tag},
    choice::{Check, Checkbox, RadioGroup, Segmented},
    select::{Select, Selected},
    toast::toast_card,
    tooltip::tip_text,
};
