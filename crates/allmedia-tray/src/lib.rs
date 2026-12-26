//! The icon in the menu bar, the notification area or the tray, and its menu:
//! one interface for three systems.
//!
//! The app gives a [`TrayState`] whenever something changes, as often as it
//! likes, and gets [`TrayEvent`]s for what the user chose. What the menu says
//! and in which order is decided here; the system draws it.
//!
//! ```no_run
//! use allmedia_tray::{Panel, Tray, TrayEvent, TrayState};
//!
//! # async fn sleep(_: std::time::Duration) {}
//! # async fn run() -> Result<(), allmedia_tray::Error> {
//! // On the main thread, once the application runs.
//! let (mut tray, mut events) = Tray::new(&TrayState::default(), Panel::default())?;
//!
//! let state = TrayState { downloading: 2, speed: 5_641_339, ..TrayState::default() };
//! let mut wait = tray.set(&state);
//! while let Some(time) = wait {
//!     sleep(time).await;
//!     wait = tray.flush();
//! }
//!
//! while let Some(event) = events.next().await {
//!     if event == TrayEvent::Quit {
//!         break;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Where to make it
//!
//! [`Tray::new`] has to be called **on the main thread, from inside the closure
//! given to gpui's `Application::run`** or later. That thread runs the loop
//! through which macOS and Windows report clicks, and on macOS the application
//! object has to exist: an icon made before would have AppKit make one that is
//! not gpui's. Anywhere else it is an error, [`Error::NotMainThread`] or
//! [`Error::NotRunning`]. A [`Tray`] is neither `Send` nor `Sync`, so it cannot
//! leave the main thread afterwards:
//!
//! ```compile_fail,E0277
//! fn elsewhere(tray: allmedia_tray::Tray) {
//!     std::thread::spawn(move || drop(tray));
//! }
//! ```
//!
//! The README says what this rests on in the crates below.

mod event;
mod icon;
mod menu;
mod pace;
mod system;
mod words;

use std::fmt;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

pub use event::{Events, LimitChoice, TrayEvent};
pub use menu::{IconKind, Item, ItemId, LIMITS, Menu, Recent, TrayState};

use crate::pace::{Pace, System};
use crate::system::Platform;

/// The icon and its menu. They go when this is dropped.
///
/// Drop it before the process ends: Windows keeps the icon of a process that
/// is gone until the pointer moves over it.
pub struct Tray {
    // Dropped in this order: no click comes any more when the way is closed.
    pace: Pace<Platform>,
    _connection: event::Connection,
    /// Keeps it on the thread it was made on, on every system.
    _here: PhantomData<*const ()>,
}

impl fmt::Debug for Tray {
    /// On macOS and Windows with the menu as the system has it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Tray").field(&self.pace.system).finish()
    }
}

/// What the icon stands on, as far as the app can tell. macOS needs none of
/// it: it colours and scales the icon by itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    /// Whether the panel is dark. On Windows the taskbar's own setting comes
    /// first, and this counts only if it cannot be read.
    pub dark: bool,
    /// Pixels to a point, as `Window::scale_factor` says. For Windows; a Linux
    /// panel is given several sizes.
    pub scale: f32,
}

impl Default for Panel {
    /// Dark, as most panels are, on an ordinary screen.
    fn default() -> Self {
        Self {
            dark: true,
            scale: 1.0,
        }
    }
}

impl Tray {
    /// Shows the icon with its menu. See the [crate's page](crate) for where
    /// this can be called.
    ///
    /// On Linux this waits up to two seconds for the desktop to answer whether
    /// it has a tray, usually a few milliseconds.
    pub fn new(state: &TrayState, panel: Panel) -> Result<(Self, Events), Error> {
        system::check_thread()?;
        let (connection, events) = event::connect().ok_or(Error::AlreadyShown)?;
        let system = Platform::start(&state.menu(), state.icon(), panel)?;
        let look = system.look();
        let pace = Pace::new(system, state, look, Instant::now());
        Ok((
            Self {
                pace,
                _connection: connection,
                _here: PhantomData,
            },
            events,
        ))
    }

    /// Shows `state` from now on. Can be called for every change there is: the
    /// system hears of at most one a second, and only of what differs.
    ///
    /// Returns how long to wait before calling [`flush`](Self::flush) if the
    /// state has to wait for its turn. Without that call it would stay unseen
    /// until the next one comes.
    ///
    /// Call it after every event as well, even if nothing changed: macOS and
    /// Windows turn the tick of a clicked speed limit by themselves, and this
    /// puts it right.
    #[must_use = "the state may still wait to be shown: call `flush` after this time"]
    pub fn set(&mut self, state: &TrayState) -> Option<Duration> {
        self.pace.set(state, Instant::now())
    }

    /// Shows what [`set`](Self::set) left waiting, if its time has come.
    /// Returns the same as `set`.
    #[must_use = "the state may still wait to be shown: call `flush` after this time"]
    pub fn flush(&mut self) -> Option<Duration> {
        self.pace.flush(Instant::now())
    }

    /// Says what the icon stands on now. Returns the same as [`set`](Self::set).
    #[must_use = "the icon may still wait to be redrawn: call `flush` after this time"]
    pub fn set_panel(&mut self, panel: Panel) -> Option<Duration> {
        self.pace.system.set_panel(panel);
        self.flush()
    }

    /// Whether there is something that shows the icon. On Linux a panel can go
    /// away, and come back, while the app runs. An app whose window is hidden
    /// cannot be reached without one.
    pub fn is_shown(&self) -> bool {
        self.pace.system.is_shown()
    }
}

/// Why there is no icon.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// [`Tray::new`] was called on another thread than the main one.
    NotMainThread,
    /// [`Tray::new`] was called before the application runs (macOS).
    NotRunning,
    /// There is a [`Tray`] already.
    AlreadyShown,
    /// This desktop has no tray (Linux). An app without one ends when its
    /// window is closed.
    Unavailable(String),
    /// The system refused, in its own words.
    System(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMainThread => f.write_str("the tray icon has to be made on the main thread"),
            Self::NotRunning => f.write_str("the tray icon cannot be made before the app runs"),
            Self::AlreadyShown => f.write_str("there is a tray icon already"),
            Self::Unavailable(why) => write!(f, "this desktop has no tray: {why}"),
            Self::System(why) => write!(f, "the system refused the tray icon: {why}"),
        }
    }
}

impl std::error::Error for Error {}
