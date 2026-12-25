//! What the app leaves in its data folder for those who look for it.
//!
//! The name of a socket or pipe can be guessed, and where another user may
//! open one of the same name, a client can't tell by the name who answers.
//! So the app writes a random token to a file that only its user can read,
//! and shows in its greeting that it knows it.

use std::{fmt, fs, io, io::Write, path::Path};

use serde::{Deserialize, Serialize};

use crate::{Endpoint, Error, endpoint::io_error, sys};

/// Known to the app and to those who can read its data folder.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Token(String);

impl Token {
    fn new() -> Result<Self, Error> {
        let random = getrandom::u64().and_then(|a| Ok((a, getrandom::u64()?)));
        let (a, b) = random
            .map_err(io::Error::from)
            .map_err(io_error("get a random number"))?;
        Ok(Self(format!("{a:016x}{b:016x}")))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("…")
    }
}

/// Like the greeting, its form must never change: builds of other versions
/// read it before they know who they are talking to. New fields are ignored.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Note {
    pub(crate) token: Token,
    /// Where the app listens, if others may not come to the same answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<String>,
}

impl Note {
    /// With a token that nobody has seen yet.
    pub(crate) fn new(address: &sys::Address) -> Result<Self, Error> {
        Ok(Self {
            token: Token::new()?,
            address: address.told(),
        })
    }

    /// Where to find the app that wrote this note.
    pub(crate) fn address(&self, endpoint: &Endpoint) -> sys::Address {
        match &self.address {
            Some(told) => sys::Address::at(told),
            None => endpoint.address().clone(),
        }
    }

    /// Puts the note at `path`, whole or not at all. Only for whoever holds
    /// the lock.
    pub(crate) fn write(&self, path: &Path) -> Result<(), Error> {
        let write = || {
            let new = path.with_extension("new");
            // One that a crash left behind.
            let _ = fs::remove_file(&new);
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&new)?;
            file.write_all(&serde_json::to_vec(self)?)?;
            drop(file);
            fs::rename(&new, path)
        };
        write().map_err(io_error("leave a note for other processes"))
    }

    /// `None` if there is none that makes sense. One that is there may be of
    /// an app that crashed.
    pub(crate) fn read(path: &Path) -> Result<Option<Self>, Error> {
        match fs::read(path) {
            Ok(note) => Ok(serde_json::from_slice(&note).ok()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_error("read the note of the running app")(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_keeps_its_form() {
        let json = r#"{"token":"abc","later":1}"#;
        let note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&note).unwrap(), r#"{"token":"abc"}"#);
    }

    #[test]
    fn tokens_are_random_and_never_shown() {
        let folder = Path::new("/a");
        let address = sys::Address::new(folder, folder, folder);
        let note = || Note::new(&address).unwrap();
        let (a, b) = (note(), note());
        assert_eq!(a.token.0.len(), 32);
        assert_ne!(a.token, b.token);
        assert!(!format!("{a:?}").contains(&a.token.0));
    }
}
