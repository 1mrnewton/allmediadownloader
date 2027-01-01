//! The banner under the toolbar (§5.14): the one lasting matter of the whole
//! app that comes first. It goes by itself when its matter is over.

use std::path::PathBuf;

use gpui::{Context, Div, Window, div, prelude::*};

use super::{
    MainView,
    blocked::Whose,
    choosing,
    keys::{TabPlace, TabPlaceExt},
    needs, words,
};
use crate::{
    clipboard::{Offered, Watcher},
    paths,
    settings::Row,
    settings_window,
    ui::{Banner, BannerKind, Button, path_sentence},
    updates::{self, Newer, What},
};

/// What lasts, in the order in which the design lists it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Matter {
    /// Nothing can be saved to a folder that new downloads go to.
    Folder {
        folder: PathBuf,
        whose: Whose,
    },
    NoNetwork,
    /// The downloads that run do not fit on this disk.
    DiskLow {
        disk: Option<String>,
        missing: u64,
    },
    Ffmpeg {
        count: usize,
    },
    Waiting(choosing::Waiting),
    /// Links were copied that can be downloaded.
    Copied(Offered),
    /// There is a newer version of the app. The design has one that is ready
    /// before one that is not, and there is never more than one.
    Newer(Newer),
}

impl Matter {
    fn kind(&self) -> BannerKind {
        match self {
            Self::Folder { .. } => BannerKind::Error,
            Self::NoNetwork | Self::DiskLow { .. } | Self::Ffmpeg { .. } => BannerKind::Warning,
            Self::Waiting(_) | Self::Copied(_) | Self::Newer(_) => BannerKind::Info,
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Folder { folder, .. } => words::folder_blocked(&paths::shown(folder)),
            Self::NoNetwork => words::NO_NETWORK.to_owned(),
            Self::DiskLow { disk, missing } => words::disk_low(disk.as_deref(), *missing),
            Self::Ffmpeg { count } => words::need_ffmpeg(*count),
            Self::Waiting(waiting) => words::waiting(waiting.count),
            Self::Copied(offered) => words::copied(offered),
            Self::Newer(newer) => words::newer(newer),
        }
    }
}

/// The one that shows. Of one kind it is the first.
fn first(matters: impl IntoIterator<Item = Matter>) -> Option<Matter> {
    matters.into_iter().min_by_key(Matter::kind)
}

impl MainView {
    /// The matter the banner is about.
    pub(super) fn matter(&self) -> Option<Matter> {
        let ffmpeg = match self.list.need_ffmpeg() {
            count @ 1.. if !self.has_ffmpeg => Some(Matter::Ffmpeg { count }),
            _ => None,
        };
        let folder = self.blocked().map(|(folder, whose)| Matter::Folder {
            folder: folder.to_owned(),
            whose: whose.clone(),
        });
        let conditions = &self.conditions;
        let low = needs::disk_told(conditions).filter(|disk| disk.is_low());
        let matters = [
            folder,
            conditions.no_network.then_some(Matter::NoNetwork),
            low.map(|disk| Matter::DiskLow {
                disk: needs::called(disk, conditions),
                missing: disk.missing,
            }),
            ffmpeg,
            self.waiting_banner().map(Matter::Waiting),
            self.offered.clone().map(Matter::Copied),
            self.newer.clone().map(Matter::Newer),
        ];
        first(matters.into_iter().flatten())
    }

    pub(super) fn render_banner(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let matter = self.matter()?;
        if matches!(matter, Matter::Copied(_)) && window.is_window_active() {
            self.copied.update(cx, |copied, _| copied.banner_shown());
        }
        let text = matter.text();
        let banner = |id: &'static str| Banner::new(id, matter.kind(), text.clone());
        let settings = |id: &'static str, row: Row| {
            Button::new(id, "Settings…")
                .on_press(move |_, _, cx| settings_window::open(Some(row), cx))
        };
        let banner = match &matter {
            Matter::Folder { folder, whose } => {
                let (before, after) = words::FOLDER_BLOCKED;
                let line = path_sentence("text", before, paths::shown(folder), &[after]);
                let banner = Banner::fitted("folder", matter.kind(), line);
                banner.button(match whose {
                    Whose::Category(_) => settings("folder-settings", Row::Categories),
                    // Another folder would change nothing for as long as the
                    // environment names this one. The settings say so.
                    Whose::All if self.downloads.given.is_some() => {
                        settings("folder-settings", Row::SaveTo)
                    }
                    Whose::All => {
                        let choose =
                            cx.listener(|this: &mut Self, _: &_, window: &mut _, cx: &mut _| {
                                this.choose_folder(window, cx);
                            });
                        Button::new("choose-folder", "Choose folder…").on_press(choose)
                    }
                })
            }
            Matter::NoNetwork => banner("no-network"),
            Matter::DiskLow { .. } => banner("disk-low"),
            Matter::Ffmpeg { .. } => {
                banner("ffmpeg").button(settings("ffmpeg-settings", Row::Ffmpeg))
            }
            Matter::Waiting(waiting) => banner("waiting").button(
                Button::new("choose-waiting", "Choose…")
                    .focus_handle(&self.choosing.banner_button)
                    .busy(waiting.is_busy)
                    .on_press(cx.listener(|this, _, window, cx| this.choose_all(window, cx))),
            ),
            Matter::Copied(_) => banner("copied")
                .button(
                    Button::new("download-copied", "Download")
                        .on_press(cx.listener(|this, _, _, cx| this.add_copied(cx))),
                )
                .on_close(cx.listener(|this, _, _, cx| {
                    this.copied.update(cx, Watcher::dismiss);
                })),
            Matter::Newer(newer) => {
                let banner = banner("newer").button(match newer.what {
                    What::Ready { is_busy } => Button::new("restart", "Restart")
                        .busy(is_busy)
                        .on_press(|_, _, cx| updates::restart(cx)),
                    What::Available => Button::new("download-update", "Download")
                        .on_press(|_, _, cx| updates::download(cx)),
                    What::ByHand => Button::new("release-page", "Open release page")
                        .on_press(|_, _, cx| updates::open_release_page(cx)),
                });
                // By hand it is the same page.
                let notes = newer.has_notes && newer.what != What::ByHand;
                let banner = match notes {
                    true => banner.button(
                        Button::new("whats-new", "What’s new")
                            .on_press(|_, _, cx| updates::open_notes(cx)),
                    ),
                    false => banner,
                };
                banner.on_close(|_, _, cx| updates::close_banner(cx))
            }
        };
        let at = div()
            .flex_none()
            .debug_selector(|| "banner".to_owned())
            .tab_place(TabPlace::Banner);
        let named = div().debug_selector(|| format!("banner {text}"));
        Some(at.child(named.child(banner)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::Shown;

    const GB: u64 = 1 << 30;

    /// Each with its text, in the order of the design.
    fn every_matter() -> [(Matter, &'static str); 7] {
        [
            (
                Matter::Folder {
                    folder: PathBuf::from("~/Downloads"),
                    whose: Whose::All,
                },
                "Can’t write to ~/Downloads.",
            ),
            (
                Matter::NoNetwork,
                "No internet connection. Downloads resume when it’s back.",
            ),
            (
                Matter::DiskLow {
                    disk: Some("Macintosh HD".to_owned()),
                    missing: 3 * GB + GB / 20,
                },
                "Macintosh HD is almost full. The active downloads need 3.05 GB more.",
            ),
            (Matter::Ffmpeg { count: 2 }, "2 downloads need ffmpeg."),
            (
                Matter::Waiting(choosing::Waiting {
                    count: 3,
                    is_busy: false,
                }),
                "3 downloads are waiting for your choice.",
            ),
            (
                copied(1, Shown::Link("example.com/…/file.zip".to_owned())),
                "Download the link you copied? example.com/…/file.zip",
            ),
            (
                newer(What::Ready { is_busy: false }),
                "Version 1.1 is ready. Restart to install.",
            ),
        ]
    }

    fn newer(what: What) -> Matter {
        Matter::Newer(Newer {
            version: "1.1".into(),
            what,
            has_notes: true,
        })
    }

    #[test]
    fn a_version_that_is_not_ready_is_available() {
        for what in [What::Available, What::ByHand] {
            assert_eq!(newer(what).text(), "Version 1.1 is available.");
        }
    }

    fn copied(count: usize, first: Shown) -> Matter {
        Matter::Copied(Offered { count, first })
    }

    #[test]
    fn what_was_copied_is_said_as_what_it_is() {
        let link = || Shown::Link("example.com/file.zip".to_owned());
        let named = || Shown::Magnet(Some("A film".to_owned()));
        for (matter, text) in [
            (
                copied(1, named()),
                "Download the magnet link you copied? A film",
            ),
            (
                copied(1, Shown::Magnet(None)),
                "Download the magnet link you copied?",
            ),
            (
                copied(3, link()),
                "Download the 3 links you copied? example.com/file.zip and 2 more",
            ),
            (
                copied(2, named()),
                "Download the 2 links you copied? A film and 1 more",
            ),
            (
                copied(2, Shown::Magnet(None)),
                "Download the 2 links you copied?",
            ),
        ] {
            assert_eq!(matter.text(), text);
        }
    }

    #[test]
    fn each_matter_has_the_text_of_the_design() {
        for (matter, text) in every_matter() {
            assert_eq!(matter.text(), text);
        }
        let nameless = Matter::DiskLow {
            disk: None,
            missing: GB,
        };
        assert_eq!(
            nameless.text(),
            "The disk is almost full. The active downloads need 1.00 GB more."
        );
    }

    #[test]
    fn of_two_matters_the_one_that_the_design_has_first_shows() {
        let every = every_matter().map(|(matter, _)| matter);
        for (i, before) in every.iter().enumerate() {
            assert_eq!(first([before.clone()]).as_ref(), Some(before));
            for after in &every[i + 1..] {
                let shown = first([before.clone(), after.clone()]);
                assert_eq!(shown.as_ref(), Some(before), "with {after:?}");
                assert!(before.kind() <= after.kind());
            }
        }
        assert_eq!(first([]), None);
        // An error comes first wherever it stands.
        let [folder, network, ..] = every;
        assert_eq!(first([network, folder.clone()]), Some(folder));
    }
}
