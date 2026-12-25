//! Small widgets every region of the window shares. They take every colour
//! and size from the theme.

mod bar;
mod button;
mod icon;

pub(crate) use bar::{BarFill, mark_bar, segment_bar};
pub(crate) use button::{icon_button, primary_button, small_button};
pub(crate) use icon::{icon, mark, spinner};
