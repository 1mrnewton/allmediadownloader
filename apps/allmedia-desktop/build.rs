//! The icon and the version of the program for Windows. gpui takes the icon
//! for its windows out of the program.

use std::error::Error;

#[path = "../../packaging/windows/resource.rs"]
mod resource;

fn main() -> Result<(), Box<dyn Error>> {
    resource::embed("allmedia.exe", "All Media Downloader")
}
