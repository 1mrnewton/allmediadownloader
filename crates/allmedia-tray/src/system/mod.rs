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
    use objc2_app_kit::NSRunningApplication;
    use objc2_core_foundation::CFRunLoop;

    if objc2::MainThreadMarker::new().is_none() {
        return Err(Error::NotMainThread);
    }
    // Before the application runs there is no application object either. AppKit
    // would make one for the icon, of its own class, and gpui could not make
    // the one it needs any more. This asks the system about the process, which
    // makes none. gpui's `run` closure is called when the launch is finished,
    // and before the run loop is; what comes later is inside the loop, which
    // has a mode then.
    let launched = NSRunningApplication::currentApplication().isFinishedLaunching();
    let in_loop = || CFRunLoop::current().is_some_and(|current| current.current_mode().is_some());
    if launched || in_loop() {
        Ok(())
    } else {
        Err(Error::NotRunning)
    }
}

/// Whether an icon can be made here and now.
#[cfg(not(target_os = "macos"))]
pub(crate) fn check_thread() -> Result<(), Error> {
    // The standard library gives the main thread this name. None of ours is
    // called so. Windows reports clicks to the thread that made the icon, so it has to be
    // the one with gpui's message loop.
    if std::thread::current().name() == Some("main") {
        Ok(())
    } else {
        Err(Error::NotMainThread)
    }
}
