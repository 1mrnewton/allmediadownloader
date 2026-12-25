//! Small widgets every region of the window shares. They take every colour
//! and size from the theme.

// The window adopts the widgets marked `dead_code` in the next round; until
// then only the gallery (`examples/widgets.rs`) uses them.
#[allow(dead_code)]
mod badge;
#[allow(dead_code)] // For the next round.
mod banner;
mod bar;
#[allow(dead_code)] // `Button` and `IconButton`, for the next round.
mod button;
#[allow(dead_code)] // For the next round.
mod choice;
#[allow(dead_code)] // For the next round.
mod dialog;
#[allow(dead_code)] // For the next round.
mod focus;
mod icon;
#[allow(dead_code)] // For the next round.
mod menu;
#[allow(dead_code)] // For the next round.
mod popup;
#[allow(dead_code)] // For the next round.
mod select;
#[allow(dead_code)] // For the next round.
mod surface;
#[allow(dead_code)] // For the next round.
mod toast;
#[allow(dead_code)] // For the next round.
mod tooltip;

pub(crate) use bar::{BarFill, mark_bar, segment_bar};
pub(crate) use button::{icon_button, primary_button, small_button};
pub(crate) use icon::{icon, mark, spinner};

#[allow(unused_imports)] // For the next round.
pub(crate) use {
    badge::{TagKind, count, state_dot, tag},
    banner::{Banner, BannerKind},
    button::{Button, ButtonKind, ButtonSize, IconButton},
    choice::{Check, Checkbox, RadioGroup, Segmented},
    dialog::{Dialog, DialogEvent, DialogText},
    focus::keyboard_root,
    menu::{Menu, MenuEntry, MenuItem, menu_at, menu_below},
    select::{Select, Selected},
    toast::{Toast, ToastKind, Toasts, toast_card},
    tooltip::{TooltipExt, cut_text, tip_text},
};
