//! Moves through the gallery with a keyboard that nobody holds: the keys go
//! to the window as if the system had sent them. gpui has no such way in for
//! the mouse outside its own tests.

use std::{cell::Cell, collections::BTreeMap, process, rc::Rc, time::Duration};

use gpui::{
    AnyWindowHandle, App, AsyncApp, Context, Div, Entity, FocusHandle, Global, IntoElement,
    Keystroke, Result, SharedString, Window, WindowHandle, WindowOptions, div, prelude::*,
};

use crate::{
    Gallery,
    scrolling::Scrolled,
    theme::MS_PANEL_OUT,
    ui::{Menu, MenuItem},
};

/// A control of the gallery, or a few that belong together.
struct Place {
    /// Holds the focus of what is inside; it never has the focus itself.
    focus: FocusHandle,
    /// How many stops Tab makes in it. A disabled control has none.
    stops: usize,
}

/// Everything in the gallery that has a name.
#[derive(Default)]
struct Places(BTreeMap<SharedString, Place>);

impl Global for Places {}

/// Puts `control` into the gallery under a name.
pub(crate) fn named(
    name: impl Into<SharedString>,
    stops: usize,
    control: impl IntoElement,
    cx: &mut App,
) -> Div {
    let name = name.into();
    let focus = match cx.default_global::<Places>().0.get(&name) {
        Some(place) => place.focus.clone(),
        None => cx.focus_handle(),
    };
    let place = Place {
        focus: focus.clone(),
        stops,
    };
    cx.default_global::<Places>().0.insert(name, place);
    div()
        .track_focus(&focus)
        .relative()
        .flex()
        .min_w_0()
        .child(control)
}

/// How many frames it takes until a change has settled.
const FRAMES: usize = 4;

/// Holds the keyboard.
pub(crate) struct Driver {
    window: AnyWindowHandle,
    gallery: Entity<Gallery>,
    cx: AsyncApp,
}

impl Driver {
    pub(crate) fn new(window: WindowHandle<Gallery>, cx: &mut App) -> Result<Self> {
        Ok(Self {
            window: window.into(),
            gallery: window.entity(cx)?,
            cx: cx.to_async(),
        })
    }

    /// Runs `act` with the window. Without one there is nothing left to do.
    fn with<R>(&mut self, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let done = self
            .window
            .update(&mut self.cx, |_, window, cx| act(window, cx));
        match done {
            Ok(done) => done,
            Err(_) => {
                eprintln!("the window was closed");
                process::exit(1);
            }
        }
    }

    /// Looks at the gallery.
    pub(crate) fn read<R>(&mut self, look: impl FnOnce(&Gallery, &Window, &App) -> R) -> R {
        let gallery = self.gallery.clone();
        self.with(|window, cx| look(gallery.read(cx), window, cx))
    }

    /// Does something to the gallery that no key and no button does.
    pub(crate) async fn change(
        &mut self,
        change: impl FnOnce(&mut Gallery, &mut Window, &mut Context<Gallery>),
    ) {
        let gallery = self.gallery.clone();
        self.with(|window, cx| gallery.update(cx, |gallery, cx| change(gallery, window, cx)));
        self.settle().await;
    }

    /// Waits until what was done is on screen: focus that was lost is given
    /// back in the frames that follow. A window that is covered draws no
    /// frames, and this waits until it is seen again.
    pub(crate) async fn settle(&mut self) {
        for _ in 0..FRAMES {
            let drawn = Rc::new(Cell::new(false));
            let seen = drawn.clone();
            self.with(|window, _| window.on_next_frame(move |_, _| seen.set(true)));
            while !drawn.get() {
                self.pause(MS_PANEL_OUT / 10).await;
            }
        }
    }

    pub(crate) async fn pause(&mut self, millis: u64) {
        let time = Duration::from_millis(millis);
        self.cx.background_executor().timer(time).await;
    }

    /// The name of what has the focus.
    pub(crate) fn focused(&mut self) -> Option<SharedString> {
        self.with(|window, cx| {
            let places = cx.global::<Places>().0.iter();
            let held: Vec<_> = places
                .map(|(name, place)| (name.clone(), place.focus.clone()))
                .collect();
            held.into_iter()
                .find(|(_, focus)| focus.contains_focused(window, cx))
                .map(|(name, _)| name)
        })
    }

    /// The names, and how many stops each has.
    pub(crate) fn names(&mut self) -> Vec<(SharedString, usize)> {
        self.with(|_, cx| {
            let places = cx.global::<Places>().0.iter();
            places
                .map(|(name, place)| (name.clone(), place.stops))
                .collect()
        })
    }

    pub(crate) async fn key(&mut self, source: &str) {
        match Keystroke::parse(source) {
            Ok(stroke) => {
                self.with(|window, cx| window.dispatch_keystroke(stroke, cx));
                self.settle().await;
            }
            Err(e) => eprintln!("no such key: {e}"),
        }
    }

    pub(crate) async fn keys(&mut self, sources: &[&str]) {
        for source in sources {
            self.key(source).await;
        }
    }

    /// Does what a word like `list:0.5` says. Says whether it is one.
    pub(crate) async fn scroll(&mut self, word: &str) -> bool {
        let Some((name, share)) = word.split_once(':') else {
            return false;
        };
        let (Some(which), Ok(share)) = (Scrolled::named(name), share.parse()) else {
            return false;
        };
        self.scroll_to(which, share).await;
        true
    }

    /// Scrolls `which` until it is `share` of the way down.
    pub(crate) async fn scroll_to(&mut self, which: Scrolled, share: f32) {
        self.change(|gallery, _, cx| {
            gallery.scrolling.go(which, share, cx);
            cx.notify();
        })
        .await;
    }

    /// Opens a menu in another window, which never comes on screen, and
    /// closes it again.
    pub(crate) fn menu_elsewhere(&mut self) -> Result<()> {
        let options = WindowOptions {
            focus: false,
            show: false,
            ..WindowOptions::default()
        };
        let other = self
            .cx
            .open_window(options, |_, cx| cx.new(|_| gpui::Empty))?;
        other.update(&mut self.cx, |_, window, cx| {
            let menu = Menu::open(vec![MenuItem::new("Elsewhere").into()], window, cx);
            menu.update(cx, |menu, cx| menu.close(window, cx));
        })
    }
}
