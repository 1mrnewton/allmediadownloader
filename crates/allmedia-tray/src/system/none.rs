//! A system this crate has no tray for.

use crate::icon::{Ink, Look};
use crate::menu::{IconKind, ItemId, Menu};
use crate::pace::{Change, System};
use crate::{Error, Panel};

/// Cannot be made.
#[derive(Debug)]
pub(crate) enum Nothing {}

impl Nothing {
    pub(crate) fn start(_: &Menu, _: IconKind, _: Panel) -> Result<Self, Error> {
        Err(Error::Unavailable(
            "there is no tray for this system".to_owned(),
        ))
    }

    pub(crate) fn set_panel(&mut self, _: Panel) {}

    pub(crate) fn is_shown(&self) -> bool {
        false
    }
}

impl System for Nothing {
    fn look(&self) -> Look {
        Look {
            ink: Ink::OnDark,
            sizes: &[],
        }
    }

    fn apply(&mut self, _: &Change<'_>) -> Result<(), String> {
        Ok(())
    }

    fn take_toggled(&mut self) -> Vec<ItemId> {
        Vec::new()
    }
}
