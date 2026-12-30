//! The user's own logins, for posts that need one: which sites there are
//! cookies of, how they are taken from a `cookies.txt` that the user picked,
//! and what the windows say about it (§5.13).
//!
//! The core reads, keeps and sends them. What is here asks for it and shows
//! what may be shown: names of sites, dates and numbers. The name and the
//! value of a cookie never get into this process's windows, and nothing here
//! opens a browser's own store.
//!
//! - [`Cookies`]: the list of saved ones, one for all windows
//! - [`Importer`]: the picker and the dialog, one for each window
//! - [`Wanted`] and [`SignIns`]: which site a failed download needs, and
//!   whether there is something new to try it with
//! - [`words`]: the sentences

mod dialog;
mod importer;
mod offer;
mod saved;
#[cfg(test)]
pub(crate) mod tests;
mod wanted;
pub(crate) mod words;

pub(crate) use {
    importer::{Importer, NotImported},
    saved::{Cookies, Imported},
    wanted::{SignIns, Wanted},
};
