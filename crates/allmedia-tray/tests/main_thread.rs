//! Where a tray can be made and where not. A test harness runs its tests on
//! threads of its own, so this has none: its `main` is the test, and nothing
//! here ever shows an icon.

use allmedia_tray::{Error, Panel, Tray, TrayState};

fn main() {
    let new = || Tray::new(&TrayState::default(), Panel::default()).map(drop);

    let elsewhere = std::thread::spawn(new)
        .join()
        .expect("an error and no panic");
    assert_eq!(elsewhere, Err(Error::NotMainThread));

    // The right thread, and too early: no application runs here.
    #[cfg(target_os = "macos")]
    assert_eq!(new(), Err(Error::NotRunning));

    // Nor does an error leave the place of the one tray taken.
    #[cfg(target_os = "macos")]
    assert_eq!(new(), Err(Error::NotRunning));

    println!("main_thread: ok");
}
