//! The systems' own icons and menus, behind [`System`](crate::pace::System).

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) use native::Native as Platform;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::Linux as Platform;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod none;
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub(crate) use none::Nothing as Platform;

use crate::Error;

/// Whether an icon can be made here and now.
#[cfg(target_os = "macos")]
pub(crate) fn check_thread() -> Result<(), Error> {
    use objc2_core_foundation::CFRunLoop;

    if objc2::MainThreadMarker::new().is_none() {
        return Err(Error::NotMainThread);
    }
    // Before the application runs there is no application either. AppKit would
    // make one for the icon, of its own class, and the one gpui wants could
    // not be made any more. While the application runs, a loop has a mode.
    let running = CFRunLoop::current().is_some_and(|run_loop| run_loop.current_mode().is_some());
    if running {
        Ok(())
    } else {
        Err(Error::NoRunLoop)
    }
}

/// Whether an icon can be made here and now.
#[cfg(not(target_os = "macos"))]
pub(crate) fn check_thread() -> Result<(), Error> {
    // The standard library gives this name to the main thread and to no other.
    // Windows reports clicks to the thread that made the icon, so it has to be
    // the one with gpui's message loop.
    if std::thread::current().name() == Some("main") {
        Ok(())
    } else {
        Err(Error::NotMainThread)
    }
}
