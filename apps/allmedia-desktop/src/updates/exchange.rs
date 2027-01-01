//! "Restart": everything stands still and is saved, the new version takes the
//! place of this one, and starts once this one has ended.

use std::{future::Future, pin::Pin};

use allmedia_core::{CoreError, CoreHandle};
use allmedia_update::{Install, InstallError, Installed, Ready, Running, Updates};
use tracing::{info, warn};

/// What puts a new version in place. A test has one that does nothing but tell.
pub(crate) trait Installer: Send + Sync {
    /// Whether this file can take the place of the app. Changes nothing.
    fn plan(&self, ready: &Ready) -> Result<Box<dyn Planned>, InstallError>;
}

pub(crate) trait Planned: Send {
    fn carry_out(self: Box<Self>) -> Doing<Box<dyn InPlace>>;
}

pub(crate) trait InPlace: Send {
    /// Has the new version start when this process has ended.
    fn start_again(self: Box<Self>) -> Result<(), InstallError>;
}

pub(crate) type Doing<T> = Pin<Box<dyn Future<Output = Result<T, InstallError>> + Send>>;

/// The real one.
pub(super) struct Real(pub(super) Running);

impl Installer for Real {
    fn plan(&self, ready: &Ready) -> Result<Box<dyn Planned>, InstallError> {
        Ok(Box::new(Install::plan(ready, &self.0)?))
    }
}

impl Planned for Install {
    fn carry_out(self: Box<Self>) -> Doing<Box<dyn InPlace>> {
        Box::pin(async move {
            installer::is_to_start_the_app(true);
            match Install::carry_out(*self).await {
                Ok(installed) => Ok(Box::new(installed) as Box<dyn InPlace>),
                Err(e) => {
                    installer::is_to_start_the_app(false);
                    Err(e)
                }
            }
        })
    }
}

impl InPlace for Installed {
    fn start_again(self: Box<Self>) -> Result<(), InstallError> {
        Installed::start_again::<String>(*self, [])
    }
}

/// Why the app goes on as it was.
#[derive(Debug)]
pub(super) enum Stopped {
    /// Something could not be saved, so the app must not end now.
    NotSaved,
    /// The app is ending already, another way.
    Ending,
    Refused(InstallError),
}

impl Stopped {
    /// What happened and what to do, in one sentence or two. `None`: nothing is
    /// to be said.
    pub(super) fn sentence(&self) -> Option<String> {
        match self {
            Self::NotSaved => Some(NOT_SAVED.to_owned()),
            Self::Ending => None,
            Self::Refused(why) => Some(why.to_string()),
        }
    }
}

const NOT_SAVED: &str =
    "The downloads couldn’t be saved, so nothing was installed. Free up space, then try again.";

impl From<InstallError> for Stopped {
    fn from(e: InstallError) -> Self {
        Self::Refused(e)
    }
}

/// Does all of it but the end of this process, which is the caller's. If it
/// fails, whatever ran runs again.
///
/// The core only stands still for it: one that has stopped can't go on, and the
/// last save of the app stops it. That comes after this, on the one way out, and
/// has nothing left to wait for.
pub(super) async fn exchange(
    core: &CoreHandle,
    updates: &Updates,
    installer: &dyn Installer,
) -> Result<(), Stopped> {
    let done = steps(core, updates, installer).await;
    if let Err(why) = &done {
        warn!("the update was not installed: {why:?}");
        // Only a core that has stopped refuses this.
        let _ = core.go_on().await;
    }
    done
}

async fn steps(
    core: &CoreHandle,
    updates: &Updates,
    installer: &dyn Installer,
) -> Result<(), Stopped> {
    match core.stand_still().await {
        Ok(()) => {}
        Err(CoreError::Shutdown) => return Err(Stopped::Ending),
        Err(e) => {
            warn!("{e}");
            return Err(Stopped::NotSaved);
        }
    }
    // Now, and not when the user was told of it: the file may have changed.
    let ready = updates.ready().await.map_err(InstallError::from)?;
    let ready = ready.ok_or(InstallError::Changed)?;
    info!(version = %ready.version, "putting the update in place");
    let in_place = installer.plan(&ready)?.carry_out().await?;
    in_place.start_again()?;
    Ok(())
}

pub(super) use installer::is_to_start_the_app;

#[cfg(not(windows))]
mod installer {
    /// The new version is started by the one before it.
    pub(in crate::updates) fn is_to_start_the_app(_: bool) {}
}

/// On Windows the installer replaces the app on its own, after this process has
/// ended, and starts the new version if it is told to. An install that the user
/// does by hand starts nothing.
#[cfg(windows)]
mod installer {
    use tracing::warn;
    use windows_registry::CURRENT_USER;

    /// `packaging/windows/allmedia.wxs` reads both names.
    const KEY: &str = r"Software\AllMediaDownloader\Update";
    const VALUE: &str = "StartAfter";

    /// Without it the new version is in place and has to be opened by hand, so
    /// it is no reason to stop.
    pub(in crate::updates) fn is_to_start_the_app(yes: bool) {
        if !yes {
            // Mostly there is none.
            let _ = CURRENT_USER.remove_tree(KEY);
            return;
        }
        let noted = CURRENT_USER
            .create(KEY)
            .and_then(|key| key.set_string(VALUE, "1"));
        if let Err(e) = noted {
            warn!("the installer won’t start the new version: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_stopped_it_is_one_short_message() {
        assert!(NOT_SAVED.chars().count() <= 100, "{NOT_SAVED}");
        assert_eq!(Stopped::NotSaved.sentence().as_deref(), Some(NOT_SAVED));
        assert_eq!(Stopped::Ending.sentence(), None);
        let why = Stopped::from(InstallError::NoApp).sentence();
        assert_eq!(why, Some(InstallError::NoApp.to_string()));
    }
}
