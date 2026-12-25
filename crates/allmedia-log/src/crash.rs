//! Reports of crashes, kept on this computer.

mod link;
mod privacy;
mod report;
mod trace;

pub use report::{Report, unseen};

/// The app a report is about.
#[derive(Debug, Clone, Copy)]
pub struct About {
    pub name: &'static str,
    pub version: &'static str,
}
