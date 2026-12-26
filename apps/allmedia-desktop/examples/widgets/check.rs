//! Uses every control of the gallery with the keyboard and says what does not
//! behave.

use std::process;

use gpui::SharedString;

use crate::{
    Spot, ThemeChoice,
    drive::Driver,
    scrolling::Scrolled,
    theme::{KeyboardNav, MS_PANEL_OUT, ReduceMotion},
};

/// Counts what was as it should be, and prints all of it.
struct Check {
    at: Driver,
    passed: usize,
    failed: usize,
}

pub(crate) async fn run(driver: Driver) {
    let mut check = Check {
        at: driver,
        passed: 0,
        failed: 0,
    };
    check.keyboard_reaches_all().await;
    check.menus_close().await;
    check.typing_selects().await;
    check.areas_scroll().await;
    for reduced in [false, true] {
        let set = ReduceMotion(reduced);
        check.at.change(|_, _, cx| cx.set_global(set)).await;
        check.dialogs_hold_the_keyboard().await;
    }
    check.windows_have_their_own_menus().await;
    check.owners_can_go().await;
    println!("{} passed, {} failed", check.passed, check.failed);
    process::exit(i32::from(check.failed > 0));
}

impl Check {
    fn expect(&mut self, what: &str, holds: bool) {
        if holds {
            self.passed += 1;
            println!("ok      {what}");
        } else {
            self.failed += 1;
            println!("FAILED  {what}");
        }
    }

    fn acts(&mut self) -> usize {
        self.at.read(|gallery, _, _| gallery.acts)
    }

    fn last(&mut self) -> SharedString {
        self.at.read(|gallery, _, _| gallery.last.clone())
    }

    /// Whether a menu, or a dialog, has the keyboard.
    fn open(&mut self, context: &str) -> bool {
        self.at.read(|_, window, _| {
            let stack = window.context_stack();
            stack.iter().any(|entry| entry.contains(context))
        })
    }

    fn popup(&mut self) -> bool {
        self.open("Menu") || self.open("Dialog")
    }

    /// Whether the ring shows, once the window is the active one.
    fn ringed(&mut self) -> bool {
        self.at
            .read(|_, _, cx| cx.try_global::<KeyboardNav>().is_some_and(|nav| nav.0))
    }

    fn has_focus(&mut self, name: &str) -> bool {
        self.at.focused().is_some_and(|focused| focused == name)
    }

    /// Whether nothing is open any more and `name` has the focus.
    fn back_on(&mut self, name: &str) -> bool {
        self.has_focus(name) && !self.popup()
    }

    async fn expect_back(&mut self, name: &str) {
        // A dialog fades out first.
        self.at.pause(MS_PANEL_OUT).await;
        self.at.settle().await;
        let back = self.back_on(name);
        self.expect("  and the focus goes back", back);
    }

    /// Goes to a control with Tab.
    async fn tab_to(&mut self, name: &str) {
        for _ in 0..=self.at.names().len() * 2 {
            if self.has_focus(name) {
                return;
            }
            self.at.key("tab").await;
        }
        self.expect(&format!("Tab gets to {name}"), false);
    }

    /// Tab stops at every control that can be used and at no other, and Space
    /// or an arrow does there what a click does.
    async fn keyboard_reaches_all(&mut self) {
        let ringed = self.ringed();
        self.expect("without a key there is no ring", !ringed);
        let names = self.at.names();
        self.at.key("tab").await;
        let first = self.at.focused();
        let mut walk = Vec::new();
        let stops: usize = names.iter().map(|(_, stops)| stops).sum();
        for _ in 0..stops {
            walk.push(self.at.focused());
            self.at.key("tab").await;
        }
        let round = self.at.focused() == first;
        self.expect("Tab comes round to where it began", round);
        for (name, stops) in &names {
            let times = walk.iter().flatten().filter(|at| *at == name).count();
            self.expect(
                &format!("Tab stops {stops} times at {name}"),
                times == *stops,
            );
        }

        for name in walk.into_iter().flatten() {
            let here = self.has_focus(&name) && self.ringed();
            self.expect(&format!("{name} has the focus and the ring"), here);
            let before = self.acts();
            let theme = self.at.read(|gallery, _, _| gallery.theme);
            let keys: &[&str] = match name.as_ref() {
                "theme" if theme == ThemeChoice::Dark => &["left"],
                "theme" => &["right"],
                "radio" => &["down"],
                "select" | "select tall" | "select lost" => &["space", "down", "enter"],
                "number" | "wrong number" => &["up"],
                "command" => &["a", "enter"],
                _ => &["space"],
            };
            self.at.keys(keys).await;
            let popup = self.popup();
            let acted = self.acts() > before || popup;
            let busy = name.contains("busy");
            self.expect(&format!("  {} there", keys.join(", ")), acted != busy);
            if popup {
                self.at.key("escape").await;
                self.at.pause(MS_PANEL_OUT).await;
                self.at.settle().await;
            }
            let back = self.back_on(&name);
            self.expect("  and the focus is still there", back);
            self.at.key("tab").await;
        }
    }

    async fn menus_close(&mut self) {
        self.tab_to("more").await;
        self.at.key("space").await;
        let open = self.open("Menu");
        self.expect("Space opens the menu", open);
        self.at.key("escape").await;
        let back = self.back_on("more");
        self.expect("Escape closes it, the focus goes back", back);

        self.at.keys(&["enter", "down", "enter"]).await;
        let last = self.last();
        self.expect("Return chooses the next item", last == "Menu: Open");
        self.expect_back("more").await;

        self.at.keys(&["enter", "up", "up", "up", "up"]).await;
        self.at.keys(&["right", "down"]).await;
        self.at.key("escape").await;
        let open = self.open("Menu");
        self.expect("Escape closes the submenu alone", open);
        self.at.keys(&["right", "down", "enter"]).await;
        let last = self.last();
        self.expect("a submenu's item is chosen", last == "Menu: 512 KB/s");

        self.tab_to("select").await;
        self.at.key("space").await;
        self.at
            .change(|gallery, window, cx| {
                let at = window.viewport_size().center();
                gallery.open_menu(Spot::Pointer(at), window, cx);
            })
            .await;
        let open = self.open("Menu");
        self.expect("a second menu opens over the first", open);
        self.at.key("escape").await;
        let back = self.back_on("select");
        self.expect("  one Escape closes both, the focus goes back", back);

        self.tab_to("corner").await;
        self.at.keys(&["space", "down", "enter"]).await;
        let last = self.last();
        self.expect("a menu in the corner is used", last == "Menu: Open");
        self.expect_back("corner").await;
    }

    async fn typing_selects(&mut self) {
        self.tab_to("select").await;
        self.at
            .keys(&["space", "n", "o", "space", "l", "enter"])
            .await;
        let last = self.last();
        self.expect("typing goes to a value", last == "Select: 0");
        self.at.keys(&["down", "2", "enter"]).await;
        let last = self.last();
        self.expect("one letter does as well", last == "Select: 3");
        self.at.keys(&["down", "z", "enter"]).await;
        let still = self.last() == last && !self.popup();
        self.expect("a letter no value begins with does nothing", still);
        self.tab_to("select tall").await;
        self.at.keys(&["space", "0", "3", ":", "3", "enter"]).await;
        let last = self.last();
        self.expect("a value out of sight is found", last == "Select: 7");
    }

    /// With the mouse this can't be done here: the tests of the scrollbar take
    /// its thumb.
    async fn areas_scroll(&mut self) {
        for which in [Scrolled::Area, Scrolled::List] {
            for (to, place) in [(0.5, "middle"), (1., "end"), (0., "top")] {
                self.at.scroll_to(which, to).await;
                let share = self.at.read(|gallery, _, _| gallery.scrolling.share(which));
                let there = (share - to).abs() < 0.001;
                self.expect(&format!("the {which:?} is brought to its {place}"), there);
            }
        }
    }

    async fn dialogs_hold_the_keyboard(&mut self) {
        for (name, answer) in [("remove", "Confirmed"), ("delete", "Cancelled")] {
            self.tab_to(name).await;
            self.at.key("enter").await;
            let mut inside = self.open("Dialog");
            for key in ["tab"; 5].into_iter().chain(["shift-tab"; 5]) {
                self.at.key(key).await;
                inside &= self.open("Dialog");
            }
            self.expect(&format!("Tab stays inside the dialog {name}"), inside);

            self.at
                .change(|gallery, window, _| window.focus(&gallery.focus))
                .await;
            let kept = self.open("Dialog");
            self.expect("  nothing behind it keeps the focus", kept);

            self.at.key("escape").await;
            let last = self.last();
            self.expect("  Escape cancels", last == "Dialog: Cancelled");
            self.expect_back(name).await;

            // The button that has the focus from the start.
            let before = self.acts();
            self.at.keys(&["enter", "space"]).await;
            let (acts, last) = (self.acts(), self.last());
            let right = acts > before && last.starts_with(&format!("Dialog: {answer}"));
            self.expect(&format!("  Space gives {answer}"), right);
            self.expect_back(name).await;
        }
        let none = self.at.read(|gallery, _, _| gallery.dialog.is_none());
        self.expect("a dialog is gone after its answer", none);

        // The way the system's menu bar opens one: without a key or a press.
        for (name, which) in [("more", "remove"), ("select", "delete")] {
            self.tab_to(name).await;
            self.at.key("space").await;
            let open = self.open("Menu");
            self.expect(&format!("the menu of {name} is open"), open);
            self.at
                .change(|gallery, window, cx| gallery.open_dialog(which, window, cx))
                .await;
            let alone = self.open("Dialog") && !self.open("Menu");
            let gone = self.at.read(|gallery, _, _| gallery.menu.is_none());
            self.expect("  a dialog closes it", alone && gone);
            self.at.key("escape").await;
            self.expect_back(name).await;
        }
    }

    async fn windows_have_their_own_menus(&mut self) {
        self.tab_to("more").await;
        self.at.key("space").await;
        let elsewhere = self.at.menu_elsewhere();
        self.expect("another window opens a menu", elsewhere.is_ok());
        let open = self.open("Menu");
        self.expect("  the one here stays", open);
        self.at
            .change(|gallery, window, cx| gallery.open_dialog("remove", window, cx))
            .await;
        let alone = self.open("Dialog") && !self.open("Menu");
        let gone = self.at.read(|gallery, _, _| gallery.menu.is_none());
        self.expect("  and a dialog here still closes it", alone && gone);
        self.at.key("escape").await;
        self.expect_back("more").await;
    }

    /// What was open is dropped with the view it belongs to.
    async fn owners_can_go(&mut self) {
        self.tab_to("more").await;
        self.at.key("space").await;
        self.at
            .change(|gallery, _, cx| {
                gallery.menu = None;
                cx.notify();
            })
            .await;
        let back = self.back_on("more");
        self.expect("a menu is dropped, the focus goes back", back);

        self.tab_to("delete").await;
        self.at.key("space").await;
        self.at
            .change(|gallery, _, cx| {
                gallery.dialog = None;
                cx.notify();
            })
            .await;
        let back = self.back_on("delete");
        self.expect("a dialog is dropped, the focus goes back", back);

        self.tab_to("select tall").await;
        self.at.key("space").await;
        self.at
            .change(|gallery, _, cx| {
                gallery.select_tall = None;
                cx.notify();
            })
            .await;
        let closed = !self.popup();
        self.expect("a select is dropped with its menu open", closed);
        self.at.settle().await;
        self.at.key("tab").await;
        let on = self.at.focused().is_some();
        self.expect("  and Tab still finds the next control", on);
    }
}
