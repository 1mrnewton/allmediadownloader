//! The icon and the version of the program for Windows.

use std::error::Error;

#[path = "../../packaging/windows/resource.rs"]
mod resource;

fn main() -> Result<(), Box<dyn Error>> {
    resource::embed(
        "allmedia-native-host.exe",
        "All Media Downloader, for browsers",
    )
}
