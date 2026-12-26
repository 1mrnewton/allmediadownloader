//! All settings together, and how one of them changes.

use std::{
    collections::BTreeMap,
    ops::Deref,
    path::{Path, PathBuf},
};

use crate::{
    categories::category_of,
    check::{self, Invalid, Wrong},
    json::VERSION,
    values::{Change, Values},
};

/// All settings. Each one is read as a field of [`Values`], such as
/// `settings.connections`, and set with [`Settings::apply`].
///
/// So there is never a value in it that a setting can't have, and
/// [`Settings::from_json`] always reads back what [`Settings::to_json`]
/// writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Of the form they were read in, if that was a newer one.
    pub(crate) version: u32,
    pub(crate) values: Values,
    /// What a newer version of the app wrote and this one does not know: the
    /// JSON of each field by its name.
    pub(crate) unknown: BTreeMap<String, String>,
}

/// What a new install has.
impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            values: Values::default(),
            unknown: BTreeMap::new(),
        }
    }
}

/// The values can be read like this, but not changed.
impl Deref for Settings {
    type Target = Values;

    fn deref(&self) -> &Values {
        &self.values
    }
}

impl Settings {
    /// The most bytes that settings can have as JSON. A longer text is not
    /// read, and a change that would make them longer is refused.
    pub const MAX_BYTES: usize = 1024 * 1024;

    /// Changes one setting and returns the change that takes it back.
    ///
    /// Two writers that each send their changes, and not all settings, do
    /// not overwrite each other's.
    ///
    /// # Errors
    ///
    /// The setting can't have this value. It then keeps the one it has.
    pub fn apply(&mut self, change: Change) -> Result<Change, Invalid> {
        let field = change.field();
        check::change(&change).map_err(|wrong| wrong.of(field))?;
        let back = self.values.replace(change);
        if self.to_json().len() > Self::MAX_BYTES {
            self.values.replace(back);
            let why = format!(
                "the settings would have more than {} bytes",
                Self::MAX_BYTES
            );
            return Err(Wrong::new("this", &why).of(field));
        }
        Ok(back)
    }

    /// The download folder. `system` is the system's Downloads folder, which
    /// it is as long as the user has not chosen another one.
    pub fn download_folder<'a>(&'a self, system: &'a Path) -> &'a Path {
        self.save_to.as_deref().unwrap_or(system)
    }

    /// The folder for a file of this name from this host: that of the first
    /// category it matches, else the download folder. For `system` see
    /// [`Settings::download_folder`], for the host [`category_of`].
    pub fn folder_for(&self, system: &Path, file_name: &str, host: Option<&str>) -> PathBuf {
        let downloads = self.download_folder(system);
        match category_of(&self.categories, file_name, host) {
            Some(category) => category.folder(downloads),
            None => downloads.to_owned(),
        }
    }
}
