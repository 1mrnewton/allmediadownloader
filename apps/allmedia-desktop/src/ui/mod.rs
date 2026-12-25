//! Small widgets every region of the window shares. They take every colour
//! and size from the theme.

// Each widget is first used by a region restyled in a later commit. The
// allowance goes with the last of them.
#![allow(dead_code, unused_imports)]

mod bar;
mod button;
mod icon;
pub(crate) mod old;

pub(crate) use bar::{BarFill, mark_bar, segment_bar};
pub(crate) use button::{icon_button, primary_button, small_button};
pub(crate) use icon::{icon, mark, spinner};
