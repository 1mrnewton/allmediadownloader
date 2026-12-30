//! The folders that files are saved to by themselves, when one of them can't
//! be written to: the download folder, or that of a category. It is looked at
//! from the first download that fails for it until files can be saved there
//! again, and for as long the banner says so (§5.14).

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use allmedia_core::{JobId, category_folder, settings::Category};
use gpui::{Context, Task};

use super::{MainView, messages::can_write};

/// How long the banner waits before it looks whether its problem is over.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// Which files go to a folder. It says as well where another one can be
/// chosen for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Whose {
    /// Those that no category has another folder for, and the folders of
    /// most categories are in there.
    All,
    /// Those of the category with this name.
    Category(String),
}

/// A folder that is looked at.
pub(super) struct Watched {
    whose: Whose,
    folder: PathBuf,
    /// The folder of the last look that found no way to write. After the user
    /// has chosen another it is the one before, until that has been looked at.
    blocked: Option<PathBuf>,
    _looks: Task<()>,
}

impl MainView {
    /// Where the files of a category go.
    pub(super) fn folder_of_category(&self, category: &Category) -> PathBuf {
        category_folder(category, &self.folder, self.downloads.given.as_deref())
    }

    /// `None` if there is no such category any more.
    fn folder_of(&self, whose: &Whose) -> Option<PathBuf> {
        match whose {
            Whose::All => Some(self.folder.clone()),
            Whose::Category(name) => {
                let mut categories = self.settings.categories.iter();
                let category = categories.find(|one| one.name == *name)?;
                Some(self.folder_of_category(category))
            }
        }
    }

    /// The name of a category whose files go to this folder.
    fn category_with(&self, folder: &Path) -> Option<String> {
        let mut categories = self.settings.categories.iter();
        let category = categories.find(|one| self.folder_of_category(one) == folder)?;
        Some(category.name.clone())
    }

    /// The first folder that can't be written to, and whose it is. The one
    /// for all comes first: those of the categories can be in it.
    pub(super) fn blocked(&self) -> Option<(&Path, &Whose)> {
        let watched = self.watched.iter();
        let blocked = watched.filter_map(|one| Some((one.blocked.as_deref()?, &one.whose)));
        blocked.min_by_key(|(_, whose)| **whose != Whose::All)
    }

    /// A download could not write to its folder. If the next ones go there as
    /// well they will fail too, so it is watched.
    pub(super) fn watch_folders_of(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.watch(Whose::All, cx);
        let Some(row) = self.list.get(id) else {
            return;
        };
        let details = &row.job.details;
        let of_category = details.category.clone().map(Whose::Category);
        // The user can have named another folder for this one alone.
        let is_there = |whose: &Whose| self.folder_of(whose) == details.folder;
        if let Some(whose) = of_category.filter(is_there)
            && details.folder.as_ref() != Some(&self.folder)
        {
            self.watch(whose, cx);
        }
    }

    fn watch(&mut self, whose: Whose, cx: &mut Context<Self>) {
        let is_watched = self.watched.iter().any(|one| one.whose == whose);
        if let Some(folder) = self.folder_of(&whose).filter(|_| !is_watched) {
            self.look_at(whose, folder, None, cx);
        }
    }

    /// Looks whether files can be saved there, until they can.
    fn look_at(
        &mut self,
        whose: Whose,
        folder: PathBuf,
        blocked: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let (at, of) = (folder.clone(), whose.clone());
        let looks = cx.spawn(async move |this, cx| {
            loop {
                let folder = at.clone();
                let looked = cx
                    .background_executor()
                    .spawn(async move { can_write(&folder) });
                let can = looked.await;
                let told = this.update(cx, |this, cx| {
                    if can {
                        this.watched.retain(|one| one.whose != of);
                        cx.notify();
                    } else if let Some(one) = this.watched.iter_mut().find(|one| one.whose == of)
                        && one.blocked.as_ref() != Some(&at)
                    {
                        one.blocked = Some(at.clone());
                        cx.notify();
                    }
                });
                if told.is_err() || can {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        });
        self.watched.push(Watched {
            whose,
            folder,
            blocked,
            _looks: looks,
        });
    }

    /// The settings are others: what was watched is where the same files go
    /// now, and that can be better or no better.
    pub(super) fn follow_folders(&mut self, cx: &mut Context<Self>) {
        for mut one in std::mem::take(&mut self.watched) {
            let (mut whose, folder) = match self.folder_of(&one.whose) {
                Some(folder) => (one.whose.clone(), folder),
                // The category can have another name now.
                None => match self.category_with(&one.folder) {
                    Some(category) => (Whose::Category(category), one.folder.clone()),
                    None => continue,
                },
            };
            if folder == self.folder {
                whose = Whose::All;
            }
            if self.watched.iter().any(|other| other.whose == whose) {
                continue;
            }
            if folder == one.folder && whose == one.whose {
                self.watched.push(one);
            } else {
                self.look_at(whose, folder, one.blocked.take(), cx);
            }
        }
        cx.notify();
    }

    /// Has this folder be one that can't be written to, or none.
    #[cfg(test)]
    pub(super) fn set_blocked(&mut self, blocked: Option<&Path>) {
        let watched = blocked.map(|folder| Watched {
            whose: Whose::All,
            folder: folder.to_owned(),
            blocked: Some(folder.to_owned()),
            _looks: Task::ready(()),
        });
        self.watched = watched.into_iter().collect();
    }

    #[cfg(test)]
    pub(super) fn blocked_folder(&self) -> Option<&Path> {
        self.blocked().map(|(folder, _)| folder)
    }
}
