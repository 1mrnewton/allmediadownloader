//! The jar the core has, and the one file it is saved in.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use allmedia_cookies::{CookieJar, Error};
use tracing::warn;

use crate::CoreConfig;

/// In the folder of the database.
const FILE: &str = "cookies.json";

/// The cookies of all sites the user has handed over. Cheap to clone; clones
/// are the same.
#[derive(Debug, Clone)]
pub(crate) struct Cookies(Arc<Kept>);

#[derive(Debug)]
struct Kept {
    /// What counts now. Never changed, only replaced as a whole, so nobody
    /// who asks for it waits for the disk.
    jar: Mutex<Arc<CookieJar>>,
    /// Held during a change: they come one after the other.
    place: Mutex<Place>,
}

/// Where the jar is saved.
#[derive(Debug)]
struct Place {
    /// `None`: nowhere, it is only in memory.
    file: Option<PathBuf>,
    /// There may be cookies in the file that are not in memory. It has to be
    /// read before it is written over.
    is_unread: bool,
}

impl Cookies {
    /// Reads what was saved. Only once the database is open: it keeps every
    /// other process of the app out, and what a save has left half done can be
    /// removed. Whatever is wrong with the file, the core starts.
    pub(crate) fn load(config: &CoreConfig) -> Self {
        let database = config.database.as_deref().filter(|_| config.cookies);
        let file = database.map(|database| database.with_file_name(FILE));
        if let Some(file) = &file {
            CookieJar::remove_leftovers(file);
        }
        let is_unread = file.is_some();
        let mut place = Place { file, is_unread };
        let jar = place.read().unwrap_or_else(|e| {
            warn!("the saved cookies are not used: {e}");
            CookieJar::new()
        });
        Self(Arc::new(Kept {
            jar: Mutex::new(Arc::new(jar)),
            place: Mutex::new(place),
        }))
    }

    /// The jar as it is now. It stays like this for whoever holds it.
    pub(super) fn now(&self) -> Arc<CookieJar> {
        lock(&self.0.jar).clone()
    }

    /// Makes a change and saves it. After an error everything is as it was,
    /// in memory and on the disk. Waits for the disk.
    pub(super) fn change<T>(
        &self,
        change: impl FnOnce(&mut CookieJar) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut place = lock(&self.0.place);
        let mut jar = match place.is_unread {
            true => place.read()?,
            false => CookieJar::clone(&self.now()),
        };
        let told = change(&mut jar)?;
        if let Some(file) = &place.file {
            jar.save(file)?;
            // There are cookies in these too, and nobody can tell of which
            // site. The user has just said which ones are to be here.
            CookieJar::remove_leftovers(file);
            let _ = fs::remove_file(aside(file));
        }
        *lock(&self.0.jar) = Arc::new(jar);
        Ok(told)
    }
}

impl Place {
    /// The jar in the file. One that is damaged, or from a newer version, is
    /// set aside: it would be in the way of the next save.
    ///
    /// An error is about the disk, and can be gone the next time.
    fn read(&mut self) -> Result<CookieJar, Error> {
        let Some(file) = &self.file else {
            return Ok(CookieJar::new());
        };
        make_private(file);
        let jar = match CookieJar::load(file) {
            Ok(jar) => jar,
            Err(e @ (Error::Io(_) | Error::NotAFile)) => return Err(e),
            Err(e) => {
                let aside = aside(file);
                match fs::rename(file, &aside) {
                    Ok(()) => warn!("{e}; the file is now {}", aside.display()),
                    Err(cause) => warn!("{e}, and the file can't be set aside: {cause}"),
                }
                CookieJar::new()
            }
        };
        self.is_unread = false;
        Ok(jar)
    }
}

fn aside(file: &Path) -> PathBuf {
    file.with_file_name(format!("{FILE}.aside"))
}

/// Takes a file from other users who can read it, because it was copied here
/// from a backup, for example. Every save makes a new one that is private.
fn make_private(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let is_open =
            |about: &fs::Metadata| about.is_file() && about.permissions().mode() & 0o077 != 0;
        if fs::metadata(file).as_ref().is_ok_and(is_open) {
            let private = fs::Permissions::from_mode(0o600);
            if let Err(e) = fs::set_permissions(file, private) {
                warn!("other users may be able to read the saved cookies: {e}");
            }
        }
    }
    // On Windows a file has the rights of its folder.
    #[cfg(not(unix))]
    let _ = file;
}

/// What is behind these locks is whole at any time, also after a panic.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
