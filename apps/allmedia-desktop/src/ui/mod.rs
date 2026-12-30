//! Small widgets every region of the window shares. They take every colour
//! and size from the theme.

mod badge;
mod banner;
mod bar;
mod button;
#[allow(dead_code)] // No window has a plain group of radio buttons yet.
mod choice;
mod dialog;
mod field;
mod fitted;
mod focus;
mod graph;
mod highlight;
mod icon;
mod menu;
mod message;
mod motion;
mod pictures;
mod popup;
mod rows;
mod scrollbar;
mod section;
mod select;
mod surface;
mod toast;
mod tooltip;

pub(crate) use {
    badge::{TagKind, count, state_dot, tag},
    banner::{Banner, BannerKind},
    bar::{
        BarFill, BarRange, RangeTip, Work, details_bar, details_working_bar, mark_bar, segment_bar,
        working_bar,
    },
    button::{Button, ButtonKind, ButtonSize, IconButton, hover_label},
    choice::{Check, Checkbox, Segmented, check_box, radio},
    dialog::{Dialog, DialogEvent, DialogText},
    field::{Field, FieldEvent, FieldLook, path_field},
    fitted::{Fitted, fitted_line, path_line, path_sentence, short_path},
    focus::{
        DIALOG, FocusBack, MENU, cycle_focus, focus_keeper, focus_keeper_in, in_menu,
        is_keyboard_nav, is_press, keyboard_root, shows_ring, tab_direction,
    },
    graph::{GraphScale, Sample, ago_at, place_of, speed_graph},
    highlight::{Typed, named_item, next_item, typed_letter},
    icon::{icon, mark},
    menu::{Menu, MenuEntry, MenuItem, close_open_menu, menu_at, menu_below},
    message::message,
    motion::{Motion, Stage},
    pictures::{Pictures, picture},
    rows::{row, rows},
    scrollbar::Scrollbar,
    section::section,
    select::{Select, Selected},
    surface::{closing_cover, fade_out, floating, panel},
    toast::{Toast, ToastKind, Toasts},
    tooltip::{TooltipExt, cut_text, whole_text},
};

// Only the gallery (`examples/widgets.rs`) shows this so far.
#[allow(unused_imports)]
pub(crate) use choice::RadioGroup;
