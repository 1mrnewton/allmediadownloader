//! Every widget of the design system in one window, for checking them by
//! eye and by hand: rest, hover, pressed, focus (Tab) and disabled.
//!
//! `ALLMEDIA_THEME=dark cargo run -p allmedia-desktop --example widgets`,
//! and the same with `light`.

use gpui::{
    App, AppContext, Application, Bounds, Context, DismissEvent, Div, Entity, FocusHandle,
    MouseButton, Pixels, Point, Render, SharedString, Subscription, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};

#[path = "../src/assets.rs"]
mod assets;
#[path = "../src/fonts.rs"]
mod fonts;
#[path = "../src/theme.rs"]
mod theme;
// The gallery shows the controls, not everything the window draws with.
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use theme::{
    BORDER, BUTTON_MIN_W, FeaturesExt, ROW_H, ROW_H_COMPACT, SP_4, SP_8, SP_12, SP_16, SP_24,
    SP_32, STATUS_BAR_H, TEXT_MD, TEXT_SM, TEXT_SM_STRONG, TextExt, Theme, ThemeChoice,
    WINDOW_DEFAULT, features_ui,
};
use ui::{
    Banner, BannerKind, Button, ButtonKind, ButtonSize, Check, Checkbox, Dialog, DialogEvent,
    DialogText, IconButton, Menu, MenuEntry, MenuItem, RadioGroup, Segmented, Select, Selected,
    TagKind, Toast, ToastKind, Toasts, TooltipExt, count, cut_text, keyboard_root, menu_at,
    menu_below, state_dot, tag,
};

const KINDS: [(&str, ButtonKind); 5] = [
    ("Primary", ButtonKind::Primary),
    ("Secondary", ButtonKind::Secondary),
    ("Quiet", ButtonKind::Quiet),
    ("Danger", ButtonKind::Danger),
    ("Link", ButtonKind::Link),
];

struct Gallery {
    focus: FocusHandle,
    font: &'static str,
    /// The last thing that happened, at the bottom of the window.
    last: SharedString,
    check: Check,
    radio: Option<usize>,
    segment: usize,
    toggled: bool,
    select: Entity<Select>,
    select_off: Entity<Select>,
    /// The open menu, and where the pointer opened it, if it did.
    menu: Option<(Entity<Menu>, Option<Point<Pixels>>, Subscription)>,
    dialog: Option<(Entity<Dialog>, [Subscription; 2])>,
    toasts: Entity<Toasts>,
}

impl Gallery {
    fn new(font: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        let sizes = ["No limit", "512 KB/s", "1 MB/s", "2 MB/s"];
        let select = cx.new(|cx| Select::new(sizes, 1, cx));
        cx.subscribe(&select, |this, select, Selected(ix), cx| {
            debug_assert_eq!(select.read(cx).chosen(), *ix);
            this.say(format!("Select: {ix}"), cx);
        })
        .detach();
        let select_off = cx.new(|cx| {
            let mut select = Select::new(sizes, 0, cx);
            select.set_disabled(true, cx);
            select
        });
        Self {
            focus: cx.focus_handle(),
            font,
            last: "Nothing pressed yet".into(),
            check: Check::Mixed,
            radio: None,
            segment: 0,
            toggled: true,
            select,
            select_off,
            menu: None,
            dialog: None,
            toasts: cx.new(|_| Toasts::new()),
        }
    }

    fn say(&mut self, what: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.last = what.into();
        cx.notify();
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

    fn open_menu(
        &mut self,
        at: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = Menu::open(Self::entries(cx), window, cx);
        let closed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, at, closed));
        cx.notify();
    }

    fn open_dialog(&mut self, danger: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = if danger {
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

    fn toast(&mut self, toast: Toast, cx: &mut Context<Self>) {
        self.toasts.update(cx, |toasts, cx| toasts.show(toast, cx));
    }

    /// Each kind of button in each size, busy and disabled.
    fn buttons(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let rows = KINDS.map(|(name, kind)| {
            let button = |id: &'static str| {
                Button::new((id, kind as usize), name)
                    .kind(kind)
                    .on_press(cx.listener(move |this, _, _, cx| {
                        this.say(format!("{name} ({id})"), cx);
                    }))
            };
            line()
                .child(button("small").size(ButtonSize::Small))
                .child(button("default"))
                .child(
                    button("large")
                        .size(ButtonSize::Large)
                        .min_width(BUTTON_MIN_W),
                )
                .child(button("icon").icon("folder"))
                .child(button("busy").busy(true))
                .child(button("busy-icon").icon("folder").busy(true))
                .child(button("disabled").disabled(true))
        });
        group(
            "Buttons: small, default, large, icon, busy, busy, disabled",
            t,
        )
        .children(rows)
    }

    fn icon_buttons(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let toggled = self.toggled;
        group("Icon buttons: default, small, toggled, disabled", t).child(
            line()
                .child(
                    IconButton::new("pause", "pause", "Pause")
                        .shortcut("Space")
                        .on_press(cx.listener(|this, _, _, cx| this.say("Pause", cx))),
                )
                .child(
                    IconButton::new("close", "close", "Close")
                        .small()
                        .on_press(cx.listener(|this, _, _, cx| this.say("Close", cx))),
                )
                .child(
                    IconButton::new("info", "info", "Show details")
                        .shortcut("⌘I")
                        .on(toggled)
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.toggled = !toggled;
                            cx.notify();
                        })),
                )
                .child(IconButton::new("retry", "retry", "Retry").disabled(true)),
        )
    }

    fn choices(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let themes = ["System", "Light", "Dark"];
        let radios = ["Ask every time", "Best quality", "Sound only"];
        group("Choices", t)
            .child(
                line()
                    .child(
                        Checkbox::new("check", "Start with the system", self.check).on_change(
                            cx.listener(|this, on: &bool, _, cx| {
                                this.check = (*on).into();
                                this.say(format!("Checkbox: {on}"), cx);
                            }),
                        ),
                    )
                    .child(Checkbox::new("check-off", "Off", false).disabled(true))
                    .child(Checkbox::new("check-on", "On", true).disabled(true))
                    .child(Checkbox::new("check-mixed", "Mixed", Check::Mixed).disabled(true)),
            )
            .child(
                line()
                    .items_start()
                    .gap(px(SP_32))
                    .child(
                        RadioGroup::new("radio", radios, self.radio).on_change(cx.listener(
                            |this, ix: &usize, _, cx| {
                                this.radio = Some(*ix);
                                this.say(format!("Radio: {ix}"), cx);
                            },
                        )),
                    )
                    .child(RadioGroup::new("radio-off", radios, Some(1)).disabled(true)),
            )
            .child(
                line()
                    .child(
                        Segmented::new("segments", themes, self.segment).on_change(cx.listener(
                            |this, ix: &usize, _, cx| {
                                this.segment = *ix;
                                this.say(format!("Segment: {ix}"), cx);
                            },
                        )),
                    )
                    .child(Segmented::new("segments-off", themes, 1).disabled(true)),
            )
            .child(
                line()
                    .child(self.select.clone())
                    .child(self.select_off.clone()),
            )
    }

    fn popups(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let menu = self.menu.as_ref();
        let below = menu.filter(|(_, at, _)| at.is_none());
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
        group("Menu (also by a right-click), dialogs, toasts", t)
            .child(
                line()
                    .child(
                        div()
                            .relative()
                            .child(IconButton::new("more", "more", "More").on_press(
                                cx.listener(|this, _, window, cx| this.open_menu(None, window, cx)),
                            ))
                            .children(below.map(|(menu, _, _)| menu_below(menu))),
                    )
                    .child(Button::new("remove", "Remove…").on_press(
                        cx.listener(|this, _, window, cx| this.open_dialog(false, window, cx)),
                    ))
                    .child(Button::new("delete", "Delete files…").on_press(
                        cx.listener(|this, _, window, cx| this.open_dialog(true, window, cx)),
                    )),
            )
            .child(line().children(toasts.into_iter().map(|(label, toast)| {
                Button::new(label, label)
                    .size(ButtonSize::Small)
                    .on_press(cx.listener(move |this, _, _, cx| this.toast(toast.clone(), cx)))
            })))
    }

    fn badges(t: &Theme) -> Div {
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
                    .child(cut_text("cut", LONG, 1).flex_1())
                    .child(cut_text("whole", "This one fits.", 1).flex_1())
                    .child(div().id("tip").child("Any element").tip("One call")),
            )
    }

    /// The places where a ring outside its control could be cut off.
    fn tight_places(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let row = |id: &'static str, height: f32| {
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
                        .child(Button::new((id, 0usize), "Retry").size(ButtonSize::Small))
                        .child(IconButton::new((id, 1usize), "more", "More")),
                )
        };
        let edge = |id: &'static str, kind| {
            Button::new(id, "At the edge")
                .kind(kind)
                .on_press(cx.listener(move |this, _, _, cx| this.say(id, cx)))
        };
        group("Rows, and the edge of a scrolling area", t)
            .child(
                div()
                    .border_t(px(BORDER))
                    .border_color(t.border_hairline)
                    .child(row("Row, 52 px", ROW_H))
                    .child(row("Compact row, 30 px", ROW_H_COMPACT))
                    .child(row("Compact row below", ROW_H_COMPACT)),
            )
            .child(
                div()
                    .id("scroll")
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(SP_12))
                    // Room for the ring: the area cuts off what is outside.
                    .p(px(SP_4))
                    .h(px(ROW_H + ROW_H_COMPACT))
                    .bg(t.bg_field)
                    .overflow_y_scroll()
                    .child(edge("edge-1", ButtonKind::Secondary))
                    .child(edge("edge-2", ButtonKind::Primary))
                    .child(LONG),
            )
    }
}

const LONG: &str = "The disk is almost full. The active downloads need 3.05 GB more, and \
                    two of them will stop before they are finished unless you make room.";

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
        let banners = div()
            .child(
                Banner::new("error", BannerKind::Error, "Can’t write to ~/Downloads.")
                    .button(Button::new("choose", "Choose folder…")),
            )
            .child(Banner::new("warning", BannerKind::Warning, LONG))
            .child(
                Banner::new(
                    "info",
                    BannerKind::Info,
                    "Version 1.1 is ready. Restart to install.",
                )
                .button(Button::new("restart", "Restart"))
                .button(Button::new("new", "What’s new"))
                .on_close(cx.listener(|this, _, _, cx| this.say("Banner closed", cx))),
            );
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
                    .child(self.icon_buttons(&t, cx))
                    .child(self.popups(&t, cx)),
            )
            .child(
                column()
                    .flex_1()
                    .child(self.choices(&t, cx))
                    .child(Self::badges(&t))
                    .child(self.tight_places(&t, cx)),
            );
        let at_pointer = self
            .menu
            .as_ref()
            .and_then(|(menu, at, _)| at.map(|at| menu_at(menu, at)));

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
                    this.open_menu(Some(event.position), window, cx);
                }),
            )
            .child(banners)
            .child(columns)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(STATUS_BAR_H))
                    .px(px(SP_16))
                    .pt(px(SP_4))
                    .bg(t.bg_chrome)
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    .child(self.last.clone()),
            )
            .children(at_pointer)
            .child(self.toasts.clone())
            .children(self.dialog.as_ref().map(|(dialog, _)| dialog.clone()))
    }
}

fn main() {
    Application::new()
        .with_assets(assets::Assets)
        .run(|cx: &mut App| {
            cx.on_window_closed(|cx| cx.quit()).detach();
            let font = fonts::register(cx);
            cx.set_global(ThemeChoice::from_env().theme(cx.window_appearance()));

            let (width, height) = WINDOW_DEFAULT;
            // Wider than the app's own window: every state stands in one row.
            let bounds = Bounds::centered(None, size(px(width * 1.25), px(height)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            let opened = cx.open_window(options, |window, cx| {
                cx.new(|cx| Gallery::new(font, window, cx))
            });
            if let Err(e) = opened {
                eprintln!("can't open the window: {e}");
                cx.quit();
                return;
            }
            cx.activate(true);
        });
}
