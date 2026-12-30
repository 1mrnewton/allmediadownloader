//! Every widget of the design system in one window, for checking them by
//! eye and by hand: rest, hover, pressed, focus (Tab) and disabled.
//!
//! `ALLMEDIA_THEME=dark cargo run -p allmedia-desktop --example widgets`,
//! and the same with `light`. The control "System, Light, Dark" in the window
//! changes the theme as well.
//!
//! After `--` it takes keys and then stays open, so that a state can be looked
//! at without a hand on the keyboard: `-- tab tab space down`. Among them,
//! `list:0.5` scrolls the long list to its middle, and `area:1` the scrolling
//! area beside it to its end.
//!
//! `-- --check` goes through the window by itself, like a user with the
//! keyboard, and says what does not behave. Leave the mouse alone while it
//! runs.

use gpui::{
    App, AppContext, Application, Bounds, Context, DismissEvent, Div, Entity, FocusHandle,
    MouseButton, Pixels, Point, Render, SharedString, Subscription, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, relative, size,
};

#[path = "../src/assets.rs"]
mod assets;
#[path = "widgets/check.rs"]
mod check;
#[path = "widgets/drive.rs"]
mod drive;
#[path = "widgets/fields.rs"]
mod fields;
#[path = "../src/fonts.rs"]
mod fonts;
#[allow(dead_code)] // The path line needs two of these.
#[path = "../src/format.rs"]
mod format;
#[allow(dead_code)] // The fields use the input of the window, but not all of it.
#[path = "../src/input.rs"]
mod input;
#[allow(dead_code)] // As above.
#[path = "../src/paths.rs"]
mod paths;
#[path = "widgets/scrolling.rs"]
mod scrolling;
#[allow(dead_code)]
#[path = "../src/theme.rs"]
mod theme;
// The gallery shows the controls, not everything the window draws with.
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use drive::{Driver, named};
use fields::Fields;
use scrolling::Scrolling;
use theme::{
    BORDER, BUTTON_MIN_W, FeaturesExt, ROW_H, ROW_H_COMPACT, ReduceMotion, SIDEBAR_W, SP_4, SP_8,
    SP_12, SP_16, SP_24, SP_32, STATUS_BAR_H, TEXT_MD, TEXT_SM, TEXT_SM_STRONG, TextExt, Theme,
    ThemeChoice, WINDOW_DEFAULT, features_ui,
};
use ui::{
    Banner, BannerKind, BarFill, Button, ButtonKind, ButtonSize, Check, Checkbox, Dialog,
    DialogEvent, DialogText, IconButton, Menu, MenuEntry, MenuItem, Motion, RadioGroup, Segmented,
    Select, Selected, Stage, TagKind, Toast, ToastKind, Toasts, TooltipExt, count, cut_text,
    keyboard_root, mark_bar, menu_at, menu_below, segment_bar, state_dot, tag, working_bar,
};

const KINDS: [(&str, ButtonKind); 5] = [
    ("Primary", ButtonKind::Primary),
    ("Secondary", ButtonKind::Secondary),
    ("Quiet", ButtonKind::Quiet),
    ("Danger", ButtonKind::Danger),
    ("Link", ButtonKind::Link),
];

/// Brings a button into the state it is shown in.
type State = fn(Button) -> Button;

/// What the open menu belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Spot {
    /// The button among the others.
    More,
    /// The button in the corner of the window, where the menu has to flip.
    Corner,
    Pointer(Point<Pixels>),
}

struct Gallery {
    focus: FocusHandle,
    font: &'static str,
    /// The last thing that happened, at the bottom of the window.
    last: SharedString,
    /// How many things have happened.
    acts: usize,
    theme: ThemeChoice,
    check: Check,
    radio: Option<usize>,
    toggled: bool,
    select: Entity<Select>,
    select_off: Entity<Select>,
    /// Its value is not among its options, as an old setting may be.
    select_lost: Entity<Select>,
    select_empty: Entity<Select>,
    /// Its menu is taller than the window. The check drops it while it is open.
    select_tall: Option<Entity<Select>>,
    fields: Fields,
    scrolling: Scrolling,
    menu: Option<(Entity<Menu>, Spot, Subscription)>,
    dialog: Option<(Entity<Dialog>, [Subscription; 2])>,
    toasts: Entity<Toasts>,
    stage: Stage,
    motion: Entity<Motion>,
}

impl Gallery {
    fn new(font: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        cx.observe_window_appearance(window, |this, window, cx| {
            this.set_theme(this.theme, window, cx);
        })
        .detach();
        let theme = ThemeChoice::from_env();
        cx.set_global(theme.theme(window.appearance()));

        let sizes = ["No limit", "512 KB/s", "1 MB/s", "2 MB/s"];
        let select = cx.new(|cx| Select::new(sizes, 1, cx));
        let hours = (0..24).flat_map(|hour| [0, 30].map(|minute| format!("{hour:02}:{minute:02}")));
        let select_tall = cx.new(|cx| Select::new(hours, 36, cx));
        let select_lost = cx.new(|cx| Select::new(sizes, sizes.len(), cx));
        for select in [&select, &select_tall, &select_lost] {
            cx.subscribe(select, |this, select, Selected(ix), cx| {
                debug_assert_eq!(select.read(cx).chosen(), *ix);
                this.say(format!("Select: {ix}"), cx);
            })
            .detach();
        }
        let stage = Stage::default();
        let select_off = cx.new(|cx| {
            let mut select = Select::new(sizes, 0, cx);
            select.set_disabled(true, cx);
            select
        });
        Self {
            focus: cx.focus_handle(),
            font,
            last: "Nothing pressed yet".into(),
            acts: 0,
            theme,
            check: Check::Mixed,
            radio: None,
            toggled: true,
            select,
            select_off,
            select_lost,
            select_empty: cx.new(|cx| Select::new([""; 0], 0, cx)),
            select_tall: Some(select_tall),
            fields: Fields::new(window, cx),
            scrolling: Scrolling::new(cx),
            menu: None,
            dialog: None,
            toasts: cx.new(|cx| Toasts::new(window, cx)),
            motion: cx.new(|_| Motion::new(stage.clone())),
            stage,
        }
    }

    fn say(&mut self, what: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.last = what.into();
        self.acts += 1;
        cx.notify();
    }

    fn set_theme(&mut self, choice: ThemeChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.theme = choice;
        cx.set_global(choice.theme(window.appearance()));
        window.refresh();
    }

    fn entries(cx: &Context<Self>) -> Vec<MenuEntry> {
        let item = |label: &'static str| {
            let gallery = cx.weak_entity();
            MenuItem::new(label).on_choose(move |_, cx| {
                let _ = gallery.update(cx, |this, cx| this.say(format!("Menu: {label}"), cx));
            })
        };
        vec![
            item("Pause").shortcut("Space").into(),
            MenuEntry::Separator,
            item("Open").shortcut("↩").into(),
            item("Show in Finder").shortcut("⇧⌘R").into(),
            item("Copy link").shortcut("⌘C").disabled(true).into(),
            MenuEntry::Separator,
            MenuEntry::Label("Torrent".into()),
            item("Download in order").checked(true).into(),
            item("Limit speed")
                .submenu(vec![
                    item("No limit").checked(true).into(),
                    item("512 KB/s").into(),
                    item("1 MB/s").into(),
                    MenuEntry::Separator,
                    item("Custom…").into(),
                ])
                .into(),
            item("A name that is far too long for the widest menu there can be").into(),
            MenuEntry::Separator,
            item("Remove from list").shortcut("⌫").into(),
            item("Delete file…").destructive().into(),
        ]
    }

    fn open_menu(&mut self, spot: Spot, window: &mut Window, cx: &mut Context<Self>) {
        let menu = Menu::open(Self::entries(cx), window, cx);
        let closed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, spot, closed));
        cx.notify();
    }

    /// A button that opens the menu under itself.
    fn more(&self, id: &'static str, spot: Spot, cx: &mut Context<Self>) -> Div {
        let open = self.menu.as_ref().filter(|(_, at, _)| *at == spot);
        let button = IconButton::new(id, "more", "More")
            .on_press(cx.listener(move |this, _, window, cx| this.open_menu(spot, window, cx)));
        div()
            .relative()
            .child(named(id, 1, button, cx))
            .children(open.map(|(menu, _, _)| menu_below(menu)))
    }

    fn open_dialog(&mut self, which: &str, window: &mut Window, cx: &mut Context<Self>) {
        let danger = which == "delete";
        let text = if which == "long" {
            DialogText {
                title: LONG.into(),
                body: format!("{LONG} {LONG}").into(),
                action: "Make room and go on".into(),
            }
        } else if danger {
            DialogText {
                title: "Delete 3 files?".into(),
                body: "The files are deleted from the disk. This can’t be undone.".into(),
                action: "Delete files".into(),
            }
        } else {
            DialogText {
                title: "Remove 3 downloads?".into(),
                body: "They leave the list. Their files stay in the folder.".into(),
                action: "Remove".into(),
            }
        };
        let dialog = Dialog::open(text, danger, window, cx);
        if danger {
            dialog.update(cx, |dialog, cx| {
                dialog.set_option("Also remove them from the list", true, cx);
            });
        }
        let answered = cx.subscribe(&dialog, |this, _, event: &DialogEvent, cx| {
            this.say(format!("Dialog: {event:?}"), cx);
        });
        let closed = cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
            this.dialog = None;
            cx.notify();
        });
        self.dialog = Some((dialog, [answered, closed]));
        cx.notify();
    }

    /// Each kind of button in each size, busy and disabled.
    fn buttons(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let rows = KINDS.map(|(name, kind)| {
            // Quiet buttons and links that work can't be reached: they look
            // and are disabled.
            let busy = usize::from(!matches!(kind, ButtonKind::Quiet | ButtonKind::Link));
            let states: [(&str, usize, State); 8] = [
                ("small", 1, |b| b.size(ButtonSize::Small)),
                ("default", 1, |b| b),
                ("large", 1, |b| {
                    b.size(ButtonSize::Large).min_width(BUTTON_MIN_W)
                }),
                ("icon", 1, |b| b.icon("folder")),
                // Wider than those above: they have room for the spinner, busy
                // or not.
                ("busy small", busy, |b| b.size(ButtonSize::Small).busy(true)),
                ("busy", busy, |b| b.busy(true)),
                ("busy icon", busy, |b| b.icon("folder").busy(true)),
                ("disabled", 0, |b| b.disabled(true)),
            ];
            line().children(states.map(|(id, stops, state)| {
                let button =
                    Button::new((id, kind as usize), name)
                        .kind(kind)
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.say(format!("{name} {id}"), cx);
                        }));
                named(format!("{name} {id}"), stops, state(button), cx)
            }))
        });
        group(
            "Buttons: small, default, large, icon, busy (3), disabled",
            t,
        )
        .children(rows)
    }

    fn icon_buttons(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let toggled = self.toggled;
        let pause = IconButton::new("pause", "pause", "Pause")
            .shortcut("Space")
            .on_press(cx.listener(|this, _, _, cx| this.say("Pause", cx)));
        let close = IconButton::new("close", "close", "Close")
            .small()
            .on_press(cx.listener(|this, _, _, cx| this.say("Close", cx)));
        let info = IconButton::new("info", "info", "Show details")
            .shortcut("⌘I")
            .on(toggled)
            .on_press(cx.listener(move |this, _, _, cx| {
                this.toggled = !toggled;
                this.say("Details", cx);
            }));
        // As in a row of a list, which has a key for it.
        let passed = IconButton::new("passed", "more", "More")
            .tab_stop(false)
            .on_press(cx.listener(|this, _, _, cx| this.say("More", cx)));
        let retry = IconButton::new("retry", "retry", "Retry").disabled(true);
        let title = "Icon buttons: default, small, toggled, passed by Tab, disabled";
        group(title, t).child(
            line()
                .child(named("pause", 1, pause, cx))
                .child(named("close", 1, close, cx))
                .child(named("info", 1, info, cx))
                .child(named("passed", 0, passed, cx))
                .child(named("retry", 0, retry, cx)),
        )
    }

    /// The two settings that change how all the widgets look.
    fn looks(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        const THEMES: [(&str, ThemeChoice); 3] = [
            ("System", ThemeChoice::System),
            ("Light", ThemeChoice::Light),
            ("Dark", ThemeChoice::Dark),
        ];
        let names = THEMES.map(|(name, _)| name);
        let chosen = THEMES.iter().position(|(_, theme)| *theme == self.theme);
        let theme = Segmented::new("theme", names, chosen.unwrap_or(0)).on_change(cx.listener(
            |this, ix: &usize, window, cx| {
                this.set_theme(THEMES[*ix].1, window, cx);
                this.say(format!("Theme: {}", THEMES[*ix].0), cx);
            },
        ));
        let theme_off = Segmented::new("theme-off", names, 1).disabled(true);
        let motion = Checkbox::new("motion", "Reduce motion", ReduceMotion::is_on(cx)).on_change(
            cx.listener(|this, on: &bool, window, cx| {
                cx.set_global(ReduceMotion(*on));
                window.refresh();
                this.say(format!("Reduce motion: {on}"), cx);
            }),
        );
        group("Segmented control, and what moves", t)
            .child(
                line()
                    .child(named("theme", 1, theme, cx))
                    .child(named("theme off", 0, theme_off, cx))
                    .child(named("motion", 1, motion, cx)),
            )
            .child(
                line()
                    .child(self.stage.spinner(t.text_secondary))
                    .child(bar(working_bar(&self.stage, t)))
                    // Its flash plays once, when the window opens.
                    .child(bar(segment_bar("completed", BarFill::Completed, t)))
                    .child(bar(segment_bar("live", LIVE, t)))
                    .child(bar(segment_bar("paused", PAUSED, t)))
                    .child(bar(mark_bar(t))),
            )
    }

    fn choices(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let radios = ["Ask every time", "Best quality", "Sound only"];
        let check = Checkbox::new("check", "Start with the system", self.check).on_change(
            cx.listener(|this, on: &bool, _, cx| {
                this.check = (*on).into();
                this.say(format!("Checkbox: {on}"), cx);
            }),
        );
        let long = Checkbox::new("check-long", LONG, self.check).on_change(cx.listener(
            |this, on: &bool, _, cx| {
                this.check = (*on).into();
                this.say(format!("Long checkbox: {on}"), cx);
            },
        ));
        let radio = RadioGroup::new("radio", radios, self.radio).on_change(cx.listener(
            |this, ix: &usize, _, cx| {
                this.radio = Some(*ix);
                this.say(format!("Radio: {ix}"), cx);
            },
        ));
        let radio_off = RadioGroup::new("radio-off", radios, Some(1)).disabled(true);
        let off = |id: &'static str, check| Checkbox::new(id, id, check).disabled(true);
        group("Checkboxes, radio buttons, selects", t)
            .child(
                line()
                    .child(named("check", 1, check, cx))
                    .child(named("Off", 0, off("Off", Check::Off), cx))
                    .child(named("On", 0, off("On", Check::On), cx))
                    .child(named("Mixed", 0, off("Mixed", Check::Mixed), cx)),
            )
            .child(
                line()
                    .items_start()
                    .gap(px(SP_32))
                    .child(named("radio", 1, radio, cx).flex_none())
                    .child(named("radio off", 0, radio_off, cx).flex_none())
                    .child(named("check long", 1, long, cx)),
            )
            .child(
                line()
                    .child(named("select", 1, self.select.clone(), cx))
                    .child(named("select off", 0, self.select_off.clone(), cx)),
            )
    }

    fn popups(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let toasts = [
            ("Done", Toast::new(ToastKind::Done, "Link copied.")),
            (
                "Undo",
                Toast::new(ToastKind::Info, "Removed 3 downloads.").action("Undo", |_, _| {}),
            ),
            ("Warning", Toast::new(ToastKind::Warning, LONG)),
            (
                "Error",
                Toast::new(
                    ToastKind::Error,
                    "Can’t open the file. It was moved or deleted.",
                ),
            ),
        ];
        let toasts = toasts.map(|(label, toast)| {
            let button = Button::new(label, label)
                .size(ButtonSize::Small)
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.toasts
                        .update(cx, |toasts, cx| toasts.show(toast.clone(), cx));
                    this.say(format!("Toast: {label}"), cx);
                }));
            named(label, 1, button, cx)
        });
        let dialogs = [
            ("remove", "Remove…"),
            ("delete", "Delete files…"),
            ("long", "A long question…"),
        ];
        let dialogs = dialogs.map(|(id, label)| {
            let button = Button::new(id, label)
                .on_press(cx.listener(move |this, _, window, cx| this.open_dialog(id, window, cx)));
            named(id, 1, button, cx)
        });
        let tall = self.select_tall.clone();
        let title = "Menus (also by a right-click), dialogs, toasts, selects without a value";
        group(title, t)
            .child(
                line()
                    .child(self.more("more", Spot::More, cx))
                    .children(tall.map(|tall| named("select tall", 1, tall, cx)))
                    .children(dialogs),
            )
            .child(
                line()
                    .children(toasts)
                    .child(named("select lost", 1, self.select_lost.clone(), cx))
                    .child(named("select empty", 0, self.select_empty.clone(), cx)),
            )
    }

    fn badges(t: &Theme, cx: &mut Context<Self>) -> Div {
        let any = div().id("tip").child("Any element").tip("One call");
        group("Tags, counts, state dots, text that was cut", t)
            .child(
                line()
                    .child(tag(TagKind::Neutral, "HDR", t))
                    .child(tag(TagKind::Accent, "Default", t))
                    .child(tag(TagKind::Warning, "Needs ffmpeg", t))
                    .child(tag(TagKind::Danger, "DRM-protected", t))
                    .children(count(12, t.text_tertiary))
                    .children(count(3, t.accent_text))
                    .children(count(0, t.state_failed))
                    .child(state_dot(t.state_failed))
                    .child(state_dot(t.state_done)),
            )
            .child(
                line()
                    .text(TEXT_MD)
                    .child(named("cut", 0, cut_text("cut", LONG, 1), cx).flex_1())
                    .child(named(
                        "whole",
                        0,
                        cut_text("whole", "This one fits.", 1),
                        cx,
                    ))
                    .child(named("tip", 0, any, cx).flex_none()),
            )
    }

    /// The places where a ring outside its control could be cut off.
    fn tight_places(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let row = |id: &'static str, height: f32, cx: &mut Context<Self>| {
            let retry = Button::new((id, 0usize), "Retry")
                .size(ButtonSize::Small)
                .on_press(cx.listener(move |this, _, _, cx| this.say(id, cx)));
            let more = IconButton::new((id, 1usize), "more", "More")
                .on_press(cx.listener(move |this, _, _, cx| this.say(id, cx)));
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .h(px(height))
                .px(px(SP_16))
                .border_b(px(BORDER))
                .border_color(t.border_hairline)
                .child(id)
                .child(
                    line()
                        .child(named(format!("{id}: retry"), 1, retry, cx))
                        .child(named(format!("{id}: more"), 1, more, cx)),
                )
        };
        let edge = |id: &'static str, kind, cx: &mut Context<Self>| {
            let button = Button::new(id, "At the edge")
                .kind(kind)
                .on_press(cx.listener(move |this, _, _, cx| this.say(id, cx)));
            named(id, 1, button, cx)
        };
        let area = div()
            .id("scroll")
            .flex()
            .flex_col()
            .items_start()
            .gap(px(SP_12))
            // Room for the ring: the area cuts off what is outside.
            .p(px(SP_4))
            .h(px(ROW_H + ROW_H_COMPACT))
            .bg(t.bg_field)
            .child(edge("edge 1", ButtonKind::Secondary, cx))
            .child(edge("edge 2", ButtonKind::Primary, cx))
            .child(LONG);
        group("Rows, and the edge of a scrolling area", t)
            .child(
                div()
                    .border_t(px(BORDER))
                    .border_color(t.border_hairline)
                    .child(row("Row", ROW_H, cx))
                    .child(row("Compact row", ROW_H_COMPACT, cx))
                    .child(row("Compact row below", ROW_H_COMPACT, cx)),
            )
            .child(self.scrolling.area(area))
    }
}

const LONG: &str = "The disk is almost full. The active downloads need 3.05 GB more, and \
                    two of them will stop before they are finished unless you make room.";

const LIVE: BarFill = BarFill::Range {
    fraction: 0.6,
    live: true,
    head: true,
};
const PAUSED: BarFill = BarFill::Range {
    fraction: 0.3,
    live: false,
    head: false,
};

/// A bar at the width of a column.
fn bar(bar: impl IntoElement) -> Div {
    div().w(relative(1.)).max_w(px(BUTTON_MIN_W)).child(bar)
}

/// A heading with what belongs to it below.
fn group(title: &'static str, t: &Theme) -> Div {
    div().flex().flex_col().gap(px(SP_8)).child(
        div()
            .text(TEXT_SM_STRONG)
            .text_color(t.text_tertiary)
            .child(title),
    )
}

fn line() -> Div {
    div().flex().items_center().gap(px(SP_12))
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let button = |id: &'static str, label: &'static str| {
            Button::new(id, label).on_press(cx.listener(move |this, _, _, cx| this.say(id, cx)))
        };
        let error = Banner::new("error", BannerKind::Error, "Can’t write to ~/Downloads.")
            .button(button("choose", "Choose folder…"));
        let warning = Banner::new("warning", BannerKind::Warning, LONG);
        let ready = "Version 1.1 is ready. Restart to install.";
        let info = Banner::new("info", BannerKind::Info, ready)
            .button(button("restart", "Restart"))
            .button(button("new", "What’s new"))
            .on_close(cx.listener(|this, _, _, cx| this.say("Banner closed", cx)));
        let whole = |banner: Div| banner.flex_col();
        let banners = div()
            .child(whole(named("banner error", 1, error, cx)))
            .child(whole(named("banner warning", 0, warning, cx)))
            .child(whole(named("banner info", 3, info, cx)));
        let column = || div().flex().flex_col().min_w_0().gap(px(SP_16));
        let columns = div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(px(SP_24))
            .p(px(SP_16))
            .child(
                column()
                    .flex_none()
                    .child(self.buttons(&t, cx))
                    .child(
                        div()
                            .flex()
                            .gap(px(SP_24))
                            .child(
                                column()
                                    .flex_none()
                                    .child(self.icon_buttons(&t, cx))
                                    .child(self.looks(&t, cx))
                                    .child(self.popups(&t, cx)),
                            )
                            .child(self.scrolling.long_list(&t).flex_1().min_w_0()),
                    )
                    .child(self.fields.draw(&t, cx)),
            )
            .child(
                column()
                    .flex_1()
                    .child(self.choices(&t, cx))
                    .child(Self::badges(&t, cx))
                    .child(self.tight_places(&t, cx)),
            );
        let at_pointer = self.menu.as_ref().and_then(|(menu, spot, _)| match spot {
            Spot::Pointer(at) => Some(menu_at(menu, *at)),
            Spot::More | Spot::Corner => None,
        });

        keyboard_root(div().id("gallery"), &self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg_sheet)
            .font_family(self.font)
            .features(features_ui())
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    this.open_menu(Spot::Pointer(event.position), window, cx);
                }),
            )
            .child(self.stage.begin())
            .child(banners)
            .child(columns)
            .child(self.motion.clone())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(STATUS_BAR_H))
                    .pl(px(SP_16))
                    .bg(t.bg_chrome)
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    .child(self.last.clone())
                    .child(self.more("corner", Spot::Corner, cx)),
            )
            .children(at_pointer)
            .children(self.dialog.as_ref().map(|(dialog, _)| dialog.clone()))
            .child(self.toasts.clone())
    }
}

fn main() {
    Application::new()
        .with_assets(assets::Assets)
        .run(|cx: &mut App| {
            cx.on_window_closed(|cx| cx.quit()).detach();
            let font = fonts::register(cx);
            input::bind_keys(cx);

            let (width, height) = WINDOW_DEFAULT;
            // Wider than the app's own window by a sidebar and one more button:
            // every state of a button stands in one row.
            let width = width + SIDEBAR_W + BUTTON_MIN_W;
            let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            let opened = cx.open_window(options, |window, cx| {
                cx.new(|cx| Gallery::new(font, window, cx))
            });
            let mut driver = match opened.and_then(|window| Driver::new(window, cx)) {
                Ok(driver) => driver,
                Err(e) => {
                    eprintln!("can't open the window: {e}");
                    cx.quit();
                    return;
                }
            };
            cx.activate(true);
            let keys: Vec<String> = std::env::args().skip(1).collect();
            cx.foreground_executor()
                .spawn(async move {
                    driver.settle().await;
                    if keys == ["--check"] {
                        check::run(driver).await;
                        return;
                    }
                    for key in &keys {
                        if !driver.scroll(key).await {
                            driver.key(key).await;
                        }
                    }
                })
                .detach();
        });
}
