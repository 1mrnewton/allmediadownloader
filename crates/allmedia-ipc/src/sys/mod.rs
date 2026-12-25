//! The local socket: a Unix socket, or a named pipe on Windows.
//!
//! Both give the same few things: an `Address`, `connect` for clients, and an
//! `Acceptor` whose existence means that this process is the app.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{Acceptor, Address, Guard, ServerStream, connect, prepare, private};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{Acceptor, Address, Guard, ServerStream, connect, prepare, private};

/// The pause before trying again what another process has to make possible.
pub(crate) const RETRY: std::time::Duration = std::time::Duration::from_millis(20);
