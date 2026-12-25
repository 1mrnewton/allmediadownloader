//! Small widgets every region of the window shares. They take every colour
//! and size from the theme.

// The window adopts the widgets marked `dead_code` in the next round; until
// then only the gallery (`examples/widgets.rs`) uses them.
#[allow(dead_code)]
mod badge;
mod bar;
#[allow(dead_code)] // `Button` and `IconButton`, for the next round.
mod button;
#[allow(dead_code)] // For the next round.
mod choice;
#[allow(dead_code)] // For the next round.
mod focus;
mod icon;
#[allow(dead_code)] // For the next round.
mod surface;
#[allow(dead_code)] // For the next round.
mod tooltip;

pub(crate) use bar::{BarFill, mark_bar, segment_bar};
pub(crate) use button::{icon_button, primary_button, small_button};
pub(crate) use icon::{icon, mark, spinner};

#[allow(unused_imports)] // For the next round.
pub(crate) use {
    badge::{TagKind, count, state_dot, tag},
    button::{Button, ButtonKind, ButtonSize, IconButton},
    choice::{Check, Checkbox, RadioGroup, Segmented},
    focus::keyboard_root,
    tooltip::{TooltipExt, cut_text, tip_text},
};
