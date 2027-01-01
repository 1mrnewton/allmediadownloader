//! Offers to download the link that was just copied, for those who want it:
//! "Watch the clipboard for links" in the settings, which is off at first.
//!
//! While it is off, nothing here looks at the clipboard. What is copied stays
//! in this process: it is not logged, not saved and not sent, and a text that
//! is no link worth an offer is dropped as soon as that is known. The banner
//! (§5.14) shows the host and the last part of the path, never a login or a
//! query.
//!
//! # What macOS says of apps that read the clipboard by themselves
//!
//! - The pasteboard has a counter that goes up with every copy
//!   ([`changeCount`]). It says nothing of what was copied, so it is what is
//!   asked every second, and only after a change is anything else.
//! - Since macOS 15.4 there is a way for the system to tell the user, and to
//!   ask, when an app reads the general pasteboard and the user has not just
//!   pasted something. Apple announced it as a "preview" for developers who
//!   switch it on for their app ([AppKit updates], April 2025). The user can
//!   then choose for each app in the System Settings: ask, always allow, or
//!   always deny ([`NSPasteboard.AccessBehavior`]). An app that is denied gets
//!   nothing and nobody is told, so nothing is read then. Whether the system
//!   asks without that switch was not tried: it would have meant to read the
//!   clipboard of whoever sits there.
//! - Nobody has to choose "ask" for that. "The default behavior for the General
//!   pasteboard is to ask upon programmatic access", says Apple of an app that
//!   has not come to the system's notice yet ([`default`]). With the first
//!   question the app becomes one that is set to ask, and is listed in the
//!   System Settings from then on.
//! - Where the system asks, it can do so after any copy, and not only after
//!   that of a link: a text has to be read before it is known to be none. Only
//!   what has no text or is marked as a secret is told apart before. This is
//!   what a user of this setting meets when a macOS asks by itself, or when
//!   the preview is switched on for the app.
//! - `detectPatterns` tells whether there is a link without reading it and
//!   without such a question. It is of no use here: it knows no magnet links,
//!   can't tell a page from a file, and its answer can't be read without
//!   `unsafe`.
//! - Before a text is read, the kinds of what was copied are asked for. The
//!   documentation doesn't say whether the system counts that as reading. A
//!   text that a password manager has marked as a secret is left alone, by the
//!   agreement at <https://nspasteboard.org>.
//!
//! [`changeCount`]: https://developer.apple.com/documentation/appkit/nspasteboard/changecount
//! [AppKit updates]: https://developer.apple.com/documentation/updates/appkit
//! [`NSPasteboard.AccessBehavior`]: https://developer.apple.com/documentation/appkit/nspasteboard/accessbehavior-swift.enum
//! [`default`]: https://developer.apple.com/documentation/appkit/nspasteboard/accessbehavior-swift.enum/default
//!
//! # The other systems
//!
//! There the clipboard is read through gpui, which has no counter to ask and
//! no way to see that a text is a secret. So the text is read each time. One
//! that is a password is no link, and is dropped like every other.
//!
//! # What a long text costs
//!
//! Nothing longer than [`links::MOST_TEXT`] is looked into or kept. To know
//! how long a text is, the system has to be asked for it: once after it was
//! copied on macOS, and on the others once in [`AFTER_LONG`]. For 50 MB on a
//! pasteboard that was made to measure this, macOS 27 took 10 ms, and a look
//! at the counter 1.5 µs. The memory is freed before the look is over.

mod links;
mod system;
#[cfg(test)]
pub(crate) mod tests;

use std::{collections::HashSet, hash::BuildHasher, rc::Rc, time::Duration};

use allmedia_core::{CoreHandle, Settings, settings::Category};
use gpui::{App, Context, Global, Task, prelude::*};

pub(crate) use links::Shown;
use links::{Copied, Key, Known, key, worth_offering};
use system::{Found, OfSystem, Source, is_hidden};

/// How often is looked whether something was copied.
const EVERY: Duration = Duration::from_secs(1);
/// The same while nothing of the app is on the screen, where nobody waits for
/// the banner. Whoever comes back finds it: that is a look of its own.
const EVERY_HIDDEN: Duration = Duration::from_secs(5);
/// How long a text that is far too long is left alone where only reading all
/// of it would tell whether it is still there.
const AFTER_LONG: Duration = Duration::from_secs(60);

/// The clipboard that is watched. Without this global there is none, and no
/// setting changes that: a test never looks at the clipboard of the machine it
/// runs on.
#[derive(Clone)]
pub(crate) struct Clipboard(Rc<dyn Source>);

impl Global for Clipboard {}

impl Clipboard {
    pub(crate) fn of_system() -> Self {
        Self(Rc::new(OfSystem))
    }
}

/// Looks at the clipboard while the setting is on, and has the offer.
pub(crate) struct Watcher {
    core: CoreHandle,
    /// Their file types tell a link to a file from a link to a page.
    categories: Vec<Category>,
    on: Option<On>,
    /// Stays when the setting is switched off and on again.
    known: Known,
    /// Those of the last copy that a banner in front has offered. They are not
    /// noted as known yet: for as long as they are among what is copied, the
    /// offer goes on, and is the same one to whoever sees it.
    shown: HashSet<Key>,
    offer: Option<Offer>,
}

/// What there is while the setting is on.
struct On {
    clipboard: Rc<dyn Source>,
    seen: Seen,
    /// Asks the core whether what was copied is in the list already.
    asking: Option<Task<()>>,
    _looks: Task<()>,
}

/// What the clipboard held at the last look, as far as it takes to notice a
/// change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// So many copies.
    Copies(isize),
    Text(Key),
    NoText,
    TooLong,
}

struct Offer {
    /// All that was copied, also what is in the list already.
    copied: Vec<Key>,
    /// What is offered of it: at least one.
    links: Vec<Copied>,
}

/// What the banner says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offered {
    pub(crate) count: usize,
    pub(crate) first: Shown,
}

impl Watcher {
    pub(crate) fn new(core: CoreHandle) -> Self {
        Self {
            core,
            categories: Vec::new(),
            on: None,
            known: Known::default(),
            shown: HashSet::new(),
            offer: None,
        }
    }

    /// Begins or stops with the setting.
    pub(crate) fn follow(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.categories.clone_from(&settings.categories);
        match (settings.watch_clipboard, &self.on) {
            (true, None) => self.on = self.begin(cx),
            (false, Some(_)) => {
                self.on = None;
                self.withdraw(cx);
            }
            _ => {}
        }
    }

    /// What is on the clipboard now was copied before anybody has asked for
    /// this. It is not offered, and where there is a counter it isn't read.
    fn begin(&self, cx: &mut Context<Self>) -> Option<On> {
        let Clipboard(clipboard) = cx.try_global::<Clipboard>()?.clone();
        let seen = match clipboard.copies() {
            Some(copies) => Seen::Copies(copies),
            None => self.seen(&clipboard.read(cx)),
        };
        let looks = cx.spawn(async move |this, cx| {
            loop {
                let Ok(pause) = this.read_with(cx, |this, cx| this.pause(cx)) else {
                    return;
                };
                cx.background_executor().timer(pause).await;
                if this.update(cx, Self::look).is_err() {
                    return;
                }
            }
        });
        Some(On {
            clipboard,
            seen,
            asking: None,
            _looks: looks,
        })
    }

    /// Until the next look.
    fn pause(&self, cx: &App) -> Duration {
        match &self.on {
            Some(On {
                seen: Seen::TooLong,
                ..
            }) => AFTER_LONG,
            _ if is_hidden(cx) => EVERY_HIDDEN,
            _ => EVERY,
        }
    }

    /// Looks whether something was copied. The window asks for one when it
    /// comes to the front.
    pub(crate) fn look(&mut self, cx: &mut Context<Self>) {
        let Some(On {
            clipboard, seen, ..
        }) = &self.on
        else {
            return;
        };
        let (now, found) = match clipboard.copies() {
            Some(copies) if *seen == Seen::Copies(copies) => return,
            Some(copies) => (Seen::Copies(copies), clipboard.read(cx)),
            None => {
                let found = clipboard.read(cx);
                let now = self.seen(&found);
                if *seen == now {
                    return;
                }
                (now, found)
            }
        };
        let links = match found {
            Found::Text(text) => worth_offering(&text, &self.core, &self.categories, &self.known),
            Found::NoText | Found::TooLong => Vec::new(),
        };
        if let Some(on) = &mut self.on {
            on.seen = now;
            on.asking = None;
        }
        self.consider(links, cx);
    }

    fn seen(&self, found: &Found) -> Seen {
        match found {
            Found::Text(text) => Seen::Text(self.known.secret.hash_one(text)),
            Found::NoText => Seen::NoText,
            Found::TooLong => Seen::TooLong,
        }
    }

    /// Offers these links, which were copied just now in the place of whatever
    /// was there, unless there is nothing new in them. One that is on offer at
    /// this moment stays so if it is among them.
    fn consider(&mut self, mut links: Vec<Copied>, cx: &mut Context<Self>) {
        let copied: Vec<Key> = links.iter().map(|link| link.key).collect();
        if self.offer.as_ref().is_some_and(|it| it.copied == copied) {
            // The same once more.
            return;
        }
        self.replace_offer(&copied, cx);
        if links.iter().all(|link| self.known.has(link.key)) {
            return;
        }
        let (core, secret) = (self.core.clone(), self.known.secret.clone());
        let listed = cx.background_spawn(async move {
            // It is shutting down. Nothing is offered any more.
            let jobs = core.list().await.ok()?;
            let keys = jobs.iter().filter_map(|job| key(&job.url, &core, &secret));
            Some(keys.collect::<HashSet<Key>>())
        });
        let asking = cx.spawn(async move |this, cx| {
            let Some(listed) = listed.await else {
                return;
            };
            links.retain(|link| !listed.contains(&link.key));
            let _ = this.update(cx, |this, cx| this.offer(copied, links, cx));
        });
        if let Some(on) = &mut self.on {
            on.asking = Some(asking);
        }
    }

    /// Offers what is new of these.
    fn offer(&mut self, copied: Vec<Key>, mut links: Vec<Copied>, cx: &mut Context<Self>) {
        if let Some(on) = &mut self.on {
            on.asking = None;
        }
        links.retain(|link| !self.known.has(link.key));
        if links.is_empty() {
            return;
        }
        self.offer = Some(Offer { copied, links });
        cx.notify();
    }

    /// The banner shows the offer in a window in front. Until then it may be
    /// replaced without anybody knowing that there was one.
    pub(crate) fn banner_shown(&mut self) {
        if let Some(offer) = &self.offer {
            self.shown.extend(offer.links.iter().map(|link| link.key));
        }
    }

    /// Takes the offer back. Its links have been offered if somebody has seen
    /// it. If not, they are offered when they are copied again.
    fn withdraw(&mut self, cx: &mut Context<Self>) {
        self.replace_offer(&[], cx);
    }

    /// The same for the sake of what was copied now, which may have some of its
    /// links. What was seen of the others is not offered again, also where the
    /// offer that had them is long gone: one that nobody saw may have taken
    /// its place, or the core may still be asked about it.
    fn replace_offer(&mut self, by: &[Key], cx: &mut Context<Self>) {
        let known = &mut self.known;
        self.shown.retain(|key| {
            let stays = by.contains(key);
            if !stays {
                known.note(*key);
            }
            stays
        });
        if self.offer.take().is_some() {
            cx.notify();
        }
    }

    /// What is in a text of the app's own. Nothing while the setting is off.
    fn keys(&self, text: &str) -> Vec<Key> {
        if self.on.is_none() || text.len() > links::MOST_TEXT {
            return Vec::new();
        }
        let words = text.split_whitespace();
        let keys = words.filter_map(|word| key(word, &self.core, &self.known.secret));
        keys.collect()
    }

    /// None of these is offered from here on.
    fn note(&mut self, keys: &[Key]) {
        for key in keys {
            self.known.note(*key);
        }
    }

    /// This app has copied something itself, such as the link of a download.
    pub(crate) fn copied_here(&mut self, text: &str, cx: &mut Context<Self>) {
        self.note(&self.keys(text));
        // It takes the place of what was copied before.
        if let Some(on) = &mut self.on {
            on.asking = None;
        }
        self.withdraw(cx);
    }

    /// Something was pasted into the link field: the user has done himself what
    /// the banner would do for him.
    pub(crate) fn pasted_here(&mut self, text: &str, cx: &mut Context<Self>) {
        let pasted = self.keys(text);
        self.note(&pasted);
        self.take_out(&pasted, cx);
    }

    /// A download with this link is in the list now.
    pub(crate) fn added(&mut self, link: &str, cx: &mut Context<Self>) {
        let added = self.keys(link);
        // The list that was asked for may be from before.
        if self.on.as_ref().is_some_and(|on| on.asking.is_some()) {
            self.note(&added);
        }
        self.take_out(&added, cx);
    }

    /// These need no offer any more. The others of the offer still do.
    fn take_out(&mut self, dealt_with: &[Key], cx: &mut Context<Self>) {
        let Some(offer) = &mut self.offer else {
            return;
        };
        let known = &mut self.known;
        let before = offer.links.len();
        offer.links.retain(|link| {
            let is_out = dealt_with.contains(&link.key);
            if is_out {
                known.note(link.key);
            }
            !is_out
        });
        let left = offer.links.len();
        if left == 0 {
            self.offer = None;
        }
        if left < before {
            cx.notify();
        }
    }

    pub(crate) fn offered(&self) -> Option<Offered> {
        let links = &self.offer.as_ref()?.links;
        Some(Offered {
            count: links.len(),
            first: links.first()?.shown.clone(),
        })
    }

    /// The links that are offered, one on a line. The offer is over: they are
    /// wanted.
    pub(crate) fn take(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let offer = self.end_offer(cx)?;
        let links: Vec<String> = offer.links.into_iter().map(|link| link.link).collect();
        Some(links.join("\n"))
    }

    /// They are not wanted.
    pub(crate) fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.end_offer(cx);
    }

    /// The offer was answered. None of its links is offered again.
    fn end_offer(&mut self, cx: &mut Context<Self>) -> Option<Offer> {
        let offer = self.offer.take()?;
        for link in &offer.links {
            self.known.note(link.key);
        }
        cx.notify();
        Some(offer)
    }
}
