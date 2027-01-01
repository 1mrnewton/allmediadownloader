//! The sheet as a person uses it: with keys and a mouse, in a window that is
//! never on screen.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use allmedia_core::{FormatKind, GoesTo, Playlist, PlaylistEntry, Url};
use gpui::{
    AppContext, Bounds, Context, Entity, FocusHandle, IntoElement, Modifiers, MouseButton, Pixels,
    Render, ScrollDelta, ScrollWheelEvent, SharedString, TestAppContext, VisualTestContext, Window,
    div, point, prelude::*, px, size,
};

use super::{names::Names, *};
use crate::{
    theme::{
        PRESET_ROW_H, ReduceMotion, SHEET_WINDOW_MARGIN, TABLE_ROW_H, Theme, WINDOW_DEFAULT,
        WINDOW_MIN,
    },
    ui::keyboard_root,
};

const MB: u64 = 1024 * 1024;

/// A window with a sheet over a control that had the focus before.
struct Host {
    root: FocusHandle,
    behind: FocusHandle,
    sheet: Option<Entity<FormatSheet>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        keyboard_root(div().size_full(), &self.root)
            .child(
                div()
                    .id("behind")
                    .track_focus(&self.behind.clone().tab_stop(true)),
            )
            .children(self.sheet.clone())
    }
}

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    host: Entity<Host>,
    sheet: Entity<FormatSheet>,
    events: Rc<RefCell<Vec<SheetEvent>>>,
}

fn open(offer: Offer, cx: &mut TestAppContext) -> Harness<'_> {
    open_with(offer, Preset::Best, cx)
}

fn open_with(offer: Offer, preset: Preset, cx: &mut TestAppContext) -> Harness<'_> {
    open_as(offer, preset, |_| (), cx)
}

fn open_as<'a>(
    offer: Offer,
    preset: Preset,
    change: impl FnOnce(&mut Options),
    cx: &'a mut TestAppContext,
) -> Harness<'a> {
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        cx.set_global(ReduceMotion(true));
    });
    let (host, cx) = cx.add_window_view(|window, cx| {
        let behind = cx.focus_handle();
        window.focus(&behind);
        Host {
            root: cx.focus_handle(),
            behind,
            sheet: None,
        }
    });
    // All of a sheet with a few formats is in sight.
    let (width, height) = WINDOW_MIN;
    cx.simulate_resize(size(px(width), px(height * 2.)));
    let mut options = Options {
        goes_to: Some(GoesTo::Folder("/downloads".into())),
        preset,
    };
    change(&mut options);
    let events = Rc::new(RefCell::new(Vec::new()));
    let sheet = cx.update(|window, cx| {
        let sheet = cx.new(|cx| FormatSheet::new(offer, options, window, cx));
        let heard = events.clone();
        cx.subscribe(&sheet, move |_, event: &SheetEvent, _| {
            heard.borrow_mut().push(event.clone());
        })
        .detach();
        host.update(cx, |host, cx| {
            host.sheet = Some(sheet.clone());
            cx.notify();
        });
        sheet
    });
    cx.run_until_parked();
    let mut harness = Harness {
        cx,
        host,
        sheet,
        events,
    };
    harness.has_been_seen();
    harness
}

impl Harness<'_> {
    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        let found = self.cx.debug_bounds(name);
        found.unwrap_or_else(|| panic!("{name} is not drawn"))
    }

    fn click(&mut self, name: &'static str) {
        let at = self.bounds(name).center();
        self.cx.simulate_click(at, Modifiers::default());
    }

    /// The pointer stays on it until its tooltip is there.
    fn rest_on(&mut self, name: &'static str) {
        let at = self.bounds(name).center();
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
    }

    fn is_in_sight(&mut self, name: &'static str) -> bool {
        let (body, row) = (self.bounds("body"), self.bounds(name));
        row.top() >= body.top() && row.bottom() <= body.bottom()
    }

    fn make_window_smallest(&mut self) {
        let (width, height) = WINDOW_MIN;
        self.cx.simulate_resize(size(px(width), px(height)));
    }

    /// Also what it shows since then has been seen.
    fn update(&mut self, act: impl FnOnce(&mut FormatSheet, &mut Context<FormatSheet>)) {
        self.sheet.update(self.cx, act);
        self.has_been_seen();
        self.cx.run_until_parked();
    }

    /// It came up long ago.
    fn has_been_seen(&mut self) {
        let at = Instant::now() - Duration::from_secs(1);
        self.sheet.update(self.cx, |sheet, _| sheet.came_up(at));
    }

    fn events(&self) -> Vec<SheetEvent> {
        self.events.take()
    }

    /// What Return downloads now, and whether it is to be remembered. The
    /// sheet can be used again after that.
    fn answer(&mut self) -> Option<(Choice, bool)> {
        self.keys("enter");
        self.update(|sheet, cx| sheet.set_busy(false, cx));
        match self.events().as_slice() {
            [] => None,
            [
                SheetEvent::Download {
                    choice, remember, ..
                },
            ] => Some((choice.clone(), *remember)),
            other => panic!("one download, not {other:?}"),
        }
    }

    fn chosen(&mut self) -> Option<Choice> {
        self.answer().map(|(choice, _)| choice)
    }

    fn message(&mut self) -> Option<String> {
        self.sheet
            .read_with(self.cx, |sheet, _| sheet.message_text())
    }

    fn focused(&mut self) -> Option<FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    fn scrolled(&mut self) -> Pixels {
        let body = self.sheet.read_with(self.cx, FormatSheet::scrolled);
        -body
    }
}

fn preset(preset: Preset, size: Size) -> PresetOffer {
    PresetOffer {
        preset,
        facts: "1080p · MP4".into(),
        size,
        reason: None,
    }
}

fn format(id: &str) -> FormatOffer {
    FormatOffer {
        id: id.into(),
        quality: Some("1080p".into()),
        kind: FormatKind::Muxed,
        format: "MP4 · H.264 · AAC".into(),
        names: None,
        bitrate_kbps: Some(4500),
        size: Size::Exact(200 * MB),
        reason: None,
    }
}

/// Four presets and as many formats as there are ids.
fn one(ids: &[&str]) -> Offer {
    Offer {
        title: Some("A title".into()),
        uploader: Some("Ama".into()),
        host: Some("example.com".into()),
        caught_in: None,
        left_out: None,
        picture: None,
        presets: vec![
            preset(Preset::Best, Size::Exact(142 * MB)),
            preset(Preset::UpTo(720), Size::About(61 * MB)),
            preset(Preset::Compatible, Size::Unknown),
            preset(Preset::Audio, Size::Exact(12 * MB)),
        ],
        contents: Contents::One {
            duration: Some(Duration::from_secs(768)),
            formats: ids.iter().map(|id| format(id)).collect(),
            sounds: Vec::new(),
            subtitles: Vec::new(),
        },
    }
}

fn formats(offer: &mut Offer) -> &mut Vec<FormatOffer> {
    match &mut offer.contents {
        Contents::One { formats, .. } => formats,
        Contents::Several(_) => panic!("one video"),
    }
}

fn videos(offer: &mut Offer) -> &mut Vec<VideoOffer> {
    match &mut offer.contents {
        Contents::Several(videos) => videos,
        Contents::One { .. } => panic!("several videos"),
    }
}

fn several(n: usize) -> Offer {
    let fit = Fit {
        size: Size::Exact(MB),
        reason: None,
    };
    let video = |ix: usize| VideoOffer {
        item: Some(ix),
        key: format!("https://example.com/{ix}"),
        title: SharedString::from(format!("Video {ix}")),
        link: None,
        duration: Some(Duration::from_secs(60)),
        host: None,
        fits: vec![fit.clone(); 4],
        reason: None,
        left_out: None,
    };
    Offer {
        contents: Contents::Several((0..n).map(video).collect()),
        ..one(&[])
    }
}

/// Links to files, as in a shared folder.
fn files(n: usize) -> Offer {
    let mut offer = several(n);
    offer.presets.clear();
    for (ix, file) in videos(&mut offer).iter_mut().enumerate() {
        file.title = format!("file-{ix}.zip").into();
        file.link = Some(format!("example.com/files/file-{ix}.zip").into());
        file.duration = None;
        file.fits.clear();
    }
    offer
}

fn picked(id: &str) -> Option<Choice> {
    Some(Choice::Format(id.into()))
}

fn items(items: &[usize]) -> Option<Choice> {
    Some(Choice::Items {
        items: items.to_vec(),
        preset: Some(Preset::Best),
    })
}

// ---- keyboard -------------------------------------------------------------------

#[gpui::test]
fn the_arrows_go_from_the_presets_into_the_table_and_back(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a", "b"]), cx);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Best)));
    // Closed, the table is not part of the group.
    sheet.keys("down down down down down");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Audio)));
    sheet.click("all formats");
    sheet.keys("down");
    assert_eq!(sheet.chosen(), picked("a"));
    sheet.keys("down down");
    assert_eq!(sheet.chosen(), picked("b"), "it stops at the last row");
    sheet.keys("up up");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Audio)));
    sheet.keys("up up up up");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Best)));
}

#[gpui::test]
fn return_downloads_what_is_chosen_once(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    sheet.keys("down enter enter");
    let wanted = SheetEvent::Download {
        choice: Choice::Preset(Preset::UpTo(720)),
        remember: false,
        folder: None,
        sound: None,
        subtitles: None,
    };
    // The second press finds the button busy.
    assert_eq!(sheet.events(), [wanted]);
}

#[gpui::test]
fn escape_cancels_and_gives_the_focus_back(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    let behind = sheet
        .host
        .read_with(sheet.cx, |host, _| host.behind.clone());
    assert_ne!(sheet.focused(), Some(behind.clone()));
    sheet.keys("escape escape");
    assert_eq!(sheet.events(), [SheetEvent::Cancel]);
    assert_eq!(sheet.focused(), Some(behind));
}

#[gpui::test]
fn a_sheet_waits_to_be_seen(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    // Only just, however long this test takes to press a key.
    let now = Instant::now() + Duration::from_secs(3600);
    sheet.sheet.update(sheet.cx, |sheet, _| sheet.came_up(now));
    sheet.keys("enter enter escape");
    sheet.click("primary");
    assert_eq!(sheet.events(), []);
    // The choice is no answer, and free.
    sheet.keys("down");
    let second = Some(Choice::Preset(Preset::UpTo(720)));
    let chosen = sheet.sheet.read_with(sheet.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, second);

    sheet.has_been_seen();
    sheet.keys("enter");
    assert!(matches!(sheet.events()[..], [SheetEvent::Download { .. }]));
}

#[gpui::test]
fn what_a_sheet_offers_is_new_as_it_comes_up_and_as_it_changes(cx: &mut TestAppContext) {
    let sheet = open(one(&["a"]), cx);
    let before = Instant::now();
    let options = Options {
        goes_to: Some(GoesTo::Folder("/downloads".into())),
        preset: Preset::Best,
    };
    let fresh = sheet.cx.update(|window, cx| {
        let fresh = cx.new(|cx| FormatSheet::new(one(&["a"]), options, window, cx));
        assert!(fresh.read(cx).since() >= before);
        fresh
    });
    let long_ago = before - Duration::from_secs(1);
    fresh.update(sheet.cx, |sheet, cx| {
        sheet.came_up(long_ago);
        assert!(sheet.is_seen());
        sheet.set_offer(one(&["b"]), cx);
        assert!(sheet.since() >= before);
    });
}

#[gpui::test]
fn names_that_are_too_long_stay_apart_and_have_a_tooltip(cx: &mut TestAppContext) {
    let links = [
        "talk-part-one-1080p-final.mp4",
        "talk-part-two-1080p-final.mp4",
        "Talk%20one.mp4",
    ]
    .map(|name| Url::parse(&format!("https://a.example/{name}")).unwrap());
    let names = Rc::new(Names::of(&links.each_ref()));
    let mut offer = one(&["a", "b", "c"]);
    for (format, name) in formats(&mut offer).iter_mut().zip(names.whole()) {
        (format.quality, format.bitrate_kbps) = (None, None);
        format.format = name.clone();
        format.names = Some(names.clone());
    }
    let mut sheet = open(offer, cx);
    sheet.keys("tab space");
    let [first, second, third] = names.drawn() else {
        panic!("three names, not {:?}", names.drawn());
    };
    assert!(first.starts_with('…') && first.contains("one"), "{first}");
    assert!(
        second.starts_with('…') && second.contains("two"),
        "{second}"
    );
    assert_eq!(third, "Talk one.mp4", "there is room for it");

    // The pointer rests on the first name.
    sheet.rest_on("format 0");
    sheet.bounds("tip talk-part-one-1080p-final.mp4");
}

#[gpui::test]
fn tab_goes_round_inside_the_sheet(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    let first = sheet.focused();
    let behind = sheet
        .host
        .read_with(sheet.cx, |host, _| host.behind.clone());
    // The quality, the table's button, the checkbox, Change…, Cancel and
    // Download.
    let mut seen = vec![first.clone()];
    for _ in 1..6 {
        sheet.keys("tab");
        let now = sheet.focused();
        assert!(!seen.contains(&now), "a new stop each time");
        assert_ne!(now, Some(behind.clone()));
        seen.push(now);
    }
    sheet.keys("tab");
    assert_eq!(sheet.focused(), first, "after the last comes the first");
    sheet.keys("shift-tab");
    assert_eq!(Some(&sheet.focused()), seen.last());
}

#[gpui::test]
fn the_choice_comes_into_sight(cx: &mut TestAppContext) {
    let ids: Vec<String> = (0..14).map(|ix| ix.to_string()).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut sheet = open(one(&ids), cx);
    sheet.make_window_smallest();
    sheet.click("all formats");
    for _ in 0..17 {
        sheet.keys("down");
    }
    assert_eq!(sheet.chosen(), picked("13"));
    assert!(sheet.is_in_sight("format 13"));
    for _ in 0..17 {
        sheet.keys("up");
    }
    assert_eq!(sheet.scrolled(), px(0.));
}

#[gpui::test]
fn a_choice_far_down_is_in_sight_from_the_start(cx: &mut TestAppContext) {
    let ids: Vec<String> = (0..24).map(|ix| ix.to_string()).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut offer = one(&ids);
    for preset in &mut offer.presets {
        preset.reason = Some(Reason::not_offered());
    }
    for format in &mut formats(&mut offer)[..20] {
        format.reason = Some(Reason::Protected);
    }
    let mut sheet = open(offer, cx);
    assert_eq!(sheet.chosen(), picked("20"));
    assert!(sheet.is_in_sight("format 20"));
    // The table's button closes the table and opens it again.
    sheet.keys("tab space");
    assert_eq!(sheet.scrolled(), px(0.));
    sheet.keys("space");
    assert!(sheet.is_in_sight("format 20"));
}

#[gpui::test]
fn a_kept_choice_is_in_sight_after_the_page_was_read_again(cx: &mut TestAppContext) {
    let ids: Vec<String> = (0..14).map(|ix| ix.to_string()).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut sheet = open(one(&ids), cx);
    sheet.make_window_smallest();
    sheet.click("all formats");
    for _ in 0..17 {
        sheet.keys("down");
    }
    sheet.keys("enter");
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::Expired), cx));
    assert_eq!(sheet.scrolled(), px(0.), "the message is in sight");
    sheet.keys("enter");
    sheet.update(|sheet, cx| sheet.set_offer(one(&ids), cx));
    assert!(sheet.is_in_sight("format 13"));
    // The same when a message only goes away.
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::Expired), cx));
    sheet.update(|sheet, cx| sheet.set_message(None, cx));
    assert!(sheet.is_in_sight("format 13"));
    sheet.events();
    assert_eq!(sheet.chosen(), picked("13"));
    // Only once: the user can scroll away from it.
    sheet.scroll_down(px(-1000.));
    assert_eq!(sheet.scrolled(), px(0.));
}

#[gpui::test]
fn what_opens_or_has_the_focus_is_in_sight(cx: &mut TestAppContext) {
    let mut offer = one(&["0", "1", "2", "3", "4", "5", "6", "7"]);
    if let Contents::One { subtitles, .. } = &mut offer.contents {
        let lang = "en".to_owned();
        *subtitles = vec![SubtitleOffer {
            lang,
            automatic: false,
        }];
    }
    let mut sheet = open(offer, cx);
    sheet.make_window_smallest();
    sheet.keys("tab space");
    let body = sheet.bounds("body");
    let (button, row) = (sheet.bounds("all formats"), sheet.bounds("format 2"));
    assert!(button.top() >= body.top() && row.bottom() <= body.bottom());
    let before = sheet.scrolled();
    sheet.keys("tab");
    assert!(sheet.scrolled() > before, "on to the subtitles below");
    sheet.keys("shift-tab shift-tab");
    assert_eq!(sheet.scrolled(), px(0.));
}

// ---- choosing -------------------------------------------------------------------

#[gpui::test]
fn a_row_that_is_not_available_cannot_be_chosen(cx: &mut TestAppContext) {
    let mut offer = one(&["a", "b", "c"]);
    offer.presets[1].reason = Some(Reason::NeedsFfmpeg);
    offer.presets[3].reason = Some(Reason::not_offered());
    formats(&mut offer)[1].reason = Some(Reason::Protected);
    let mut sheet = open(offer, cx);
    sheet.click("preset 1");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Best)));
    sheet.keys("down");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Compatible)));
    sheet.click("all formats");
    sheet.keys("down");
    assert_eq!(sheet.chosen(), picked("a"), "over the last preset");
    sheet.click("format 1");
    assert_eq!(sheet.chosen(), picked("a"));
    sheet.keys("down");
    assert_eq!(sheet.chosen(), picked("c"));
    sheet.click("preset 2");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Compatible)));
}

#[gpui::test]
fn a_format_cannot_become_the_default(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    sheet.click("remember box");
    let best = Choice::Preset(Preset::Best);
    assert_eq!(sheet.answer(), Some((best.clone(), true)));
    sheet.click("all formats");
    sheet.click("format 0");
    let format = picked("a").unwrap();
    assert_eq!(sheet.answer(), Some((format.clone(), false)));
    // The box is out of use: a press on it changes nothing.
    sheet.click("remember box");
    assert_eq!(sheet.answer(), Some((format, false)));
    sheet.click("preset 0");
    assert_eq!(sheet.answer(), Some((best, true)), "it was only put aside");
}

#[gpui::test]
fn a_choice_does_not_go_out_of_sight_with_the_table(cx: &mut TestAppContext) {
    let mut sheet = open_with(one(&["a"]), Preset::Compatible, cx);
    sheet.click("all formats");
    sheet.click("format 0");
    sheet.click("all formats");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Compatible)));
}

#[gpui::test]
fn a_table_that_opens_again_is_there_for_the_keys(cx: &mut TestAppContext) {
    let mut offer = one(&["a", "b", "c"]);
    for preset in &mut offer.presets {
        preset.reason = Some(Reason::NeedsFfmpeg);
    }
    formats(&mut offer)[0].reason = Some(Reason::Protected);
    let mut sheet = open(offer, cx);
    assert_eq!(sheet.chosen(), picked("b"));
    sheet.keys("tab space");
    assert_eq!(sheet.chosen(), None, "nothing in sight can be had");
    sheet.keys("down");
    assert_eq!(sheet.chosen(), None);
    sheet.keys("space");
    assert_eq!(sheet.chosen(), picked("b"));
    sheet.keys("down");
    assert_eq!(sheet.chosen(), picked("c"));
    // The group is a stop for Tab again: the table's button, and back.
    let quality = sheet.focused();
    sheet.keys("tab");
    assert_ne!(sheet.focused(), quality);
    sheet.keys("shift-tab");
    assert_eq!(sheet.focused(), quality);
}

#[gpui::test]
fn with_nothing_available_there_is_no_download(cx: &mut TestAppContext) {
    let mut offer = one(&["a"]);
    for preset in &mut offer.presets {
        preset.reason = Some(Reason::NeedsFfmpeg);
    }
    formats(&mut offer)[0].reason = Some(Reason::NeedsFfmpeg);
    let mut sheet = open(offer, cx);
    assert_eq!(sheet.chosen(), None);
    // With where to go about it.
    let message = "Every format of this video needs ffmpeg, and it isn’t installed.";
    assert_eq!(sheet.message().as_deref(), Some(message));
    assert!(
        sheet
            .sheet
            .read_with(sheet.cx, |sheet, _| sheet.wants_ffmpeg())
    );
    sheet.click("primary");
    sheet.keys("down enter");
    assert_eq!(sheet.events(), []);
    // It has come since.
    sheet.update(|sheet, cx| sheet.set_offer(one(&["a"]), cx));
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Best)));

    // The keyboard is still in the sheet.
    sheet.keys("escape");
    assert_eq!(sheet.events(), [SheetEvent::Cancel]);
}

#[gpui::test]
fn a_default_that_is_not_available_gives_way(cx: &mut TestAppContext) {
    let mut offer = one(&["a"]);
    offer.presets[3].reason = Some(Reason::not_offered());
    let mut sheet = open_with(offer.clone(), Preset::Audio, cx);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Best)));
    // Without any preset, the first format is chosen and in sight.
    for preset in &mut offer.presets {
        preset.reason = Some(Reason::not_offered());
    }
    sheet.update(|sheet, cx| sheet.set_offer(offer, cx));
    assert_eq!(sheet.chosen(), picked("a"));
    sheet.bounds("format 0");
}

#[gpui::test]
fn languages_are_part_of_the_answer(cx: &mut TestAppContext) {
    let sound = |lang: &str, original| SoundOffer {
        lang: lang.into(),
        original,
    };
    let subtitle = SubtitleOffer {
        lang: "en".into(),
        automatic: true,
    };
    let mut offer = one(&["a"]);
    if let Contents::One {
        sounds, subtitles, ..
    } = &mut offer.contents
    {
        *sounds = vec![sound("fr", false), sound("en", true)];
        *subtitles = vec![subtitle.clone()];
    }
    let mut sheet = open(offer.clone(), cx);
    let mut answer = |keys: &str| {
        sheet.keys(keys);
        sheet.keys("enter");
        sheet.update(|sheet, cx| sheet.set_busy(false, cx));
        match sheet.events().as_slice() {
            [
                SheetEvent::Download {
                    sound, subtitles, ..
                },
            ] => (sound.clone(), subtitles.clone()),
            other => panic!("one download, not {other:?}"),
        }
    };
    assert_eq!(answer("down"), (Some("en".into()), None));
    // Past the table's button to the sound, then on to the subtitles. Return
    // in an open menu belongs to the menu.
    let (lang, _) = answer("tab tab space up enter");
    assert_eq!(lang.as_deref(), Some("fr"));
    let both = (Some("fr".into()), Some(subtitle));
    assert_eq!(answer("tab space down enter"), both);
    // Escape in a menu closes the menu alone.
    assert_eq!(answer("space escape"), both);
    sheet.update(|sheet, cx| sheet.set_offer(offer, cx));
    sheet.keys("enter");
    let kept = matches!(
        sheet.events().as_slice(),
        [SheetEvent::Download { sound: Some(sound), subtitles: Some(_), .. }] if sound == "fr"
    );
    assert!(kept, "a fresh offer keeps the languages");
}

// ---- several videos -------------------------------------------------------------

#[gpui::test]
fn the_box_for_all_is_empty_mixed_or_ticked(cx: &mut TestAppContext) {
    let mut offer = several(3);
    videos(&mut offer)[1].reason = Some(Reason::Other("Private".into()));
    let mut sheet = open(offer, cx);
    let state = |sheet: &mut Harness| {
        let (all, label) = sheet.sheet.read_with(sheet.cx, |sheet, _| {
            (sheet.all_box(), sheet.primary_label())
        });
        (all, label, sheet.chosen())
    };
    use crate::ui::Check;
    let two = (Check::On, "Download 2".to_owned(), items(&[0, 2]));
    assert_eq!(state(&mut sheet), two);
    // Private: it can't be ticked.
    sheet.click("video 1");
    assert_eq!(state(&mut sheet), two);
    sheet.click("video 0");
    let one = (Check::Mixed, "Download 1".to_owned(), items(&[2]));
    assert_eq!(state(&mut sheet), one);
    sheet.click("video 2");
    let none = (Check::Off, "Download".to_owned(), None);
    assert_eq!(state(&mut sheet), none, "zero disables the button");
    sheet.click("primary");
    assert_eq!(sheet.events(), []);
    sheet.click("video 0");
    sheet.click("all");
    assert_eq!(state(&mut sheet), two, "a mixed box ticks all");
    sheet.click("all");
    assert_eq!(state(&mut sheet), none);
}

#[gpui::test]
fn what_a_preset_does_not_give_is_not_ticked_with_it(cx: &mut TestAppContext) {
    let mut offer = several(3);
    // The second has no sound of its own, and is twice as large as the
    // others.
    let second = &mut videos(&mut offer)[1];
    second.fits[3].reason = Some(Reason::not_offered());
    second.fits[0].size = Size::Exact(2 * MB);
    let mut sheet = open(offer, cx);
    let answer = |sheet: &mut Harness| {
        let label = sheet
            .sheet
            .read_with(sheet.cx, |sheet, _| sheet.primary_label());
        (label, sheet.chosen())
    };
    let of = |items: &[usize], preset| {
        let (items, preset) = (items.to_vec(), Some(preset));
        Some(Choice::Items { items, preset })
    };
    let every = of(&[0, 1, 2], Preset::Best);
    assert_eq!(answer(&mut sheet), ("Download 3".to_owned(), every.clone()));
    // The keyboard stands on it.
    sheet.keys("tab down down");
    sheet.click("preset 3");
    let sounds = ("Download 2".to_owned(), of(&[0, 2], Preset::Audio));
    assert_eq!(answer(&mut sheet), sounds);
    sheet.click("video 1");
    assert_eq!(answer(&mut sheet), sounds, "it can't be ticked");
    let all = |sheet: &mut Harness| sheet.sheet.read_with(sheet.cx, |sheet, _| sheet.all_box());
    assert_eq!(all(&mut sheet), crate::ui::Check::On);
    // It is not on it any more, but on the box for all.
    sheet.click("preset 3");
    sheet.keys("tab space");
    assert_eq!(answer(&mut sheet).1, None);
    sheet.keys("space");
    assert_eq!(answer(&mut sheet), sounds);
    // It was wanted all along.
    sheet.click("preset 0");
    assert_eq!(answer(&mut sheet).1, every);
}

#[gpui::test]
fn the_box_for_all_speaks_of_those_a_quality_greys_out_as_well(cx: &mut TestAppContext) {
    let mut offer = several(3);
    videos(&mut offer)[1].fits[3].reason = Some(Reason::not_offered());
    let mut sheet = open(offer, cx);
    let look = |sheet: &mut Harness| {
        sheet.sheet.read_with(sheet.cx, |sheet, _| {
            (sheet.selected(), sheet.primary_label())
        })
    };
    let none = ("0 of 3 selected".to_owned(), "Download".to_owned());
    // None of them, said while the second can't be had.
    sheet.click("preset 3");
    sheet.click("all");
    assert_eq!(look(&mut sheet), none);
    sheet.click("preset 0");
    assert_eq!(look(&mut sheet), none, "it does not come back ticked");
    assert_eq!(sheet.chosen(), None);
    // And all of them.
    sheet.click("preset 3");
    sheet.click("all");
    assert_eq!(look(&mut sheet).0, "2 of 3 selected");
    sheet.click("preset 0");
    assert_eq!(sheet.chosen(), items(&[0, 1, 2]));
}

#[gpui::test]
fn each_quality_has_the_total_of_what_it_gives(cx: &mut TestAppContext) {
    let mut offer = several(3);
    // The second has no sound of its own.
    videos(&mut offer)[1].fits[3].reason = Some(Reason::not_offered());
    let mut sheet = open(offer, cx);
    let totals = |sheet: &mut Harness| {
        sheet
            .sheet
            .read_with(sheet.cx, |sheet, _| sheet.gives_each())
    };
    let [three, two] = ["3.00 MB", "2.00 MB"];
    assert_eq!(totals(&mut sheet), [three, three, three, two]);
    // Whichever is chosen says nothing about the others.
    sheet.click("preset 3");
    assert_eq!(totals(&mut sheet), [three, three, three, two]);
    // What is not ticked is in none of them.
    sheet.click("video 0");
    assert_eq!(totals(&mut sheet), [two, two, two, "1.00 MB"]);
    sheet.click("preset 0");
    sheet.click("video 2");
    assert_eq!(totals(&mut sheet), ["1.00 MB", "1.00 MB", "1.00 MB", ""]);
}

#[gpui::test]
fn a_link_has_all_that_may_be_seen_of_it_in_a_tooltip(cx: &mut TestAppContext) {
    let mut offer = several(2);
    let video = &mut videos(&mut offer)[0];
    video.title = "talk.mp4".into();
    video.link = Some("a.example/one/talk.mp4".into());
    let mut sheet = open(offer, cx);
    sheet.rest_on("video 0");
    sheet.bounds("tip a.example/one/talk.mp4");
}

/// The links of `crates/allmedia-extractors/tests/onedrive.rs`.
#[gpui::test]
fn the_files_of_a_onedrive_folder_each_have_a_name(cx: &mut TestAppContext) {
    let ids = [
        "s00000000000000000000000000000002",
        "s00000000000000000000000000000003",
        "7",
    ];
    let link = |id: &str| {
        let link = format!(
            "https://onedrive.live.com/?cid=0123456789ABCDEF&id=0123456789ABCDEF%21{id}\
             &redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM%3D"
        );
        Url::parse(&link).unwrap()
    };
    let list = Playlist {
        extractor: "onedrive".into(),
        id: "0123456789ABCDEF!105".into(),
        title: Some("Field notes".into()),
        webpage_url: Url::parse("https://1drv.ms/u/s!abc").unwrap(),
        entries: ids.map(|id| PlaylistEntry::link(link(id))).to_vec(),
        left_out: vec![],
    };
    let answers = Answers {
        presets: &[],
        takes: &|_, _| Take::Nothing(Reason::not_offered()),
        reason: &|_| None,
    };
    let mut sheet = open(Offer::from_playlist(&list, &answers), cx);
    let named = sheet
        .sheet
        .read_with(sheet.cx, |sheet, _| sheet.videos_named());
    let names = ids.map(|id| format!("onedrive.live.com?id=0123456789ABCDEF!{id}"));
    assert_eq!(named, names);
    // The row has no room for all of it.
    sheet.rest_on("video 1");
    let tip = "tip onedrive.live.com?id=0123456789ABCDEF!s00000000000000000000000000000003";
    sheet.bounds(tip);
}

#[gpui::test]
fn what_is_learned_later_takes_the_place_of_no_choice(cx: &mut TestAppContext) {
    let offer = one(&["a", "b"]);
    let without = |presets: &[usize]| {
        let mut less = offer.clone();
        for at in presets {
            less.presets[*at].reason = Some(Reason::NeedsFfmpeg);
        }
        less
    };
    let mut sheet = open(offer.clone(), cx);
    let refine = |sheet: &mut Harness, offer: Offer| {
        sheet.update(|sheet, cx| sheet.refine(offer, cx));
        let read = |sheet: &FormatSheet, _: &gpui::App| (sheet.chosen(), sheet.message_text());
        sheet.sheet.read_with(sheet.cx, read)
    };
    let preset = |preset| Some(Choice::Preset(preset));
    // The default gives way, and comes back.
    let next = refine(&mut sheet, without(&[0]));
    assert_eq!(next, (preset(Preset::UpTo(720)), None));
    let best = refine(&mut sheet, offer.clone());
    assert_eq!(best, (preset(Preset::Best), None));
    // What the user has chosen stays, or nothing is chosen.
    sheet.keys("down down");
    let same = refine(&mut sheet, without(&[0, 1]));
    assert_eq!(same, (preset(Preset::Compatible), None));
    let nothing = refine(&mut sheet, without(&[2]));
    assert_eq!(nothing, (None, None));
    assert_eq!(refine(&mut sheet, offer.clone()), (None, None));

    // With nothing left it says what is missing, for as long as it is.
    let mut none = without(&[0, 1, 2, 3]);
    if let Contents::One { formats, .. } = &mut none.contents {
        for format in formats {
            format.reason = Some(Reason::NeedsFfmpeg);
        }
    }
    let (chosen, said) = refine(&mut sheet, none);
    assert_eq!(chosen, None);
    assert!(said.unwrap().contains("needs ffmpeg"));
    assert_eq!(refine(&mut sheet, offer.clone()).1, None);
}

#[gpui::test]
fn files_have_no_quality_to_ask_for(cx: &mut TestAppContext) {
    let mut offer = files(3);
    videos(&mut offer)[2].reason = Some(Reason::Other("Not there any more".into()));
    let mut sheet = open(offer.clone(), cx);
    let words = |sheet: &mut Harness| {
        sheet.sheet.read_with(sheet.cx, |sheet, _| {
            let label = sheet.kind_of_list();
            (sheet.heading().1, label, sheet.primary_label())
        })
    };
    let two = ("3 files · Ama · example.com", "Files", "Download 2");
    let two = (two.0.to_owned(), two.1, two.2.to_owned());
    assert_eq!(words(&mut sheet), two);
    for gone in ["quality", "preset 0", "remember box"] {
        assert!(sheet.cx.debug_bounds(gone).is_none(), "{gone}");
    }
    let of = |items: &[usize]| {
        let (items, preset) = (items.to_vec(), None);
        Some((Choice::Items { items, preset }, false))
    };
    assert_eq!(sheet.answer(), of(&[0, 1]));
    // The keyboard is on the box for all from the beginning.
    sheet.keys("down space");
    assert_eq!(sheet.answer(), of(&[1]));
    sheet.keys("down down space");
    assert_eq!(sheet.answer(), None, "the third is not there");
    // The arrows find the list from anywhere.
    sheet.keys("tab tab up up up space");
    assert_eq!(sheet.answer(), of(&[0, 1]));

    // Without a title the number is the heading. One is one.
    let mut one = files(1);
    one.title = None;
    sheet.update(|sheet, cx| sheet.set_offer(one, cx));
    let heading = sheet.sheet.read_with(sheet.cx, |sheet, _| sheet.heading());
    assert_eq!(heading.0, "1 file");

    // With nothing to be had there is nothing to stand on but Cancel.
    videos(&mut offer).drain(..2);
    let mut sheet = open(offer, cx);
    sheet.keys("down enter space");
    assert_eq!(sheet.events(), [SheetEvent::Cancel]);
}

#[gpui::test]
fn what_the_list_could_not_hold_is_not_part_of_the_answer(cx: &mut TestAppContext) {
    let mut offer = several(3);
    // The second row is nothing the core has a number for.
    let list = videos(&mut offer);
    (list[1].item, list[2].item) = (None, Some(1));
    list[1].reason = Some(Reason::not_reached());
    let mut sheet = open(offer, cx);
    assert_eq!(sheet.chosen(), items(&[0, 1]));
    sheet.click("video 2");
    assert_eq!(sheet.chosen(), items(&[0]));
}

/// Of several links, one leads to the page of a protected film.
#[gpui::test]
fn what_a_page_has_besides_stands_beside_its_video(cx: &mut TestAppContext) {
    let missing = "1 video is DRM-protected and can’t be downloaded";
    let mut offer = several(3);
    let long = "A title with so many words in it that it takes all the room there is in its line";
    for video in &mut videos(&mut offer)[..2] {
        (video.title, video.left_out) = (long.into(), Some(missing.into()));
    }
    // What can't be had at all says that, and nothing else.
    videos(&mut offer)[1].reason = Some(Reason::Protected);
    let mut sheet = open(offer, cx);
    for theme in [Theme::dark(), Theme::light()] {
        sheet.cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        for (width, height) in [WINDOW_MIN, WINDOW_DEFAULT] {
            sheet.cx.simulate_resize(size(px(width), px(height)));
            sheet.cx.run_until_parked();
            let names = ["video 0", "title 0", "left out 0", "length 0"];
            let [row, title, line, length] = names.map(|name| sheet.bounds(name));
            assert!(title.left() > row.left() && title.size.width > px(0.));
            assert!(title.right() <= line.left() && line.right() <= length.left());
            assert!(line.size.width >= title.size.width && length.right() <= row.right());
            assert!(line.top() >= row.top() && line.bottom() <= row.bottom());
        }
    }
    for other in ["left out 1", "left out 2"] {
        assert!(sheet.cx.debug_bounds(other).is_none(), "{other}");
    }
    sheet.rest_on("left out 0");
    sheet.bounds("tip 1 video is DRM-protected and can’t be downloaded");
}

#[gpui::test]
fn the_list_is_used_with_the_keyboard(cx: &mut TestAppContext) {
    let mut offer = several(3);
    videos(&mut offer)[1].reason = Some(Reason::Other("Private".into()));
    let mut sheet = open(offer, cx);
    // Off with all, then down over the private one to the third.
    sheet.keys("tab space down down space");
    assert_eq!(sheet.chosen(), items(&[2]));
    sheet.keys("up space");
    assert_eq!(sheet.chosen(), items(&[0, 2]));
}

#[gpui::test]
fn home_and_end_go_to_the_ends_of_the_list(cx: &mut TestAppContext) {
    let mut offer = several(100);
    videos(&mut offer)[99].reason = Some(Reason::Protected);
    let mut sheet = open(offer, cx);
    sheet.make_window_smallest();
    // Not from the qualities, and a letter does nothing.
    sheet.keys("end a");
    assert_eq!(sheet.scrolled(), px(0.));
    sheet.keys("tab a");
    assert_eq!(sheet.chosen(), items(&(0..99).collect::<Vec<_>>()));
    // The last one that can be ticked.
    sheet.keys("end space");
    assert!(sheet.is_in_sight("video 98"));
    sheet.keys("end space space");
    let all_but_it: Vec<usize> = (0..98).collect();
    assert_eq!(sheet.chosen(), items(&all_but_it));
    // The box for all of them: ticked again, and then none.
    sheet.keys("home space");
    assert!(sheet.is_in_sight("all"));
    let all: Vec<usize> = (0..99).collect();
    assert_eq!(sheet.chosen(), items(&all));
    sheet.keys("space");
    assert_eq!(sheet.chosen(), None);
}

#[gpui::test]
fn only_the_videos_in_sight_are_drawn(cx: &mut TestAppContext) {
    let mut sheet = open(several(2000), cx);
    sheet.scroll_down(px(300.));
    sheet.bounds("video 3");
    // To the end: the last one stands at the foot of the body.
    sheet.scroll_down(px(2000. * TABLE_ROW_H));
    let (body, last) = (sheet.bounds("body"), sheet.bounds("video 1999"));
    assert!(last.bottom() <= body.bottom());
    // gpui remembers the bounds of what has ever been drawn.
    for never in ["video 60", "video 1000", "video 1940"] {
        assert!(sheet.cx.debug_bounds(never).is_none(), "{never}");
    }
    sheet.click("video 1999");
    let Some(Choice::Items { items, .. }) = sheet.chosen() else {
        panic!("a list of videos");
    };
    assert_eq!((items.len(), items.last()), (1999, Some(&1998)));
}

/// However long the list is, the sheet draws what fits into it.
#[gpui::test]
fn a_list_of_thousands_draws_a_few_rows(cx: &mut TestAppContext) {
    const COUNT: usize = 5000;
    let mut sheet = open(several(COUNT), cx);
    let names: Vec<&'static str> = (0..COUNT)
        .map(|ix| &*Box::leak(format!("video {ix}").into_boxed_str()))
        .collect();
    // gpui remembers what has ever been drawn.
    let drawn = |sheet: &mut Harness| {
        let names = names.iter();
        let drawn = names.filter(|name| sheet.cx.debug_bounds(name).is_some());
        drawn.count()
    };
    let fit = (sheet.bounds("body").size.height / px(TABLE_ROW_H)).ceil() as usize;
    let first = drawn(&mut sheet);
    assert!((1..=fit + 1).contains(&first), "{first} of {fit}");
    // The keyboard goes to the end without what is between.
    sheet.keys("tab end");
    assert!(sheet.is_in_sight("video 4999"));
    let both = drawn(&mut sheet);
    assert!(both <= 2 * (fit + 1), "{both} of {fit}");
    // Neither does a press on the box for all need them.
    sheet.keys("home space");
    assert_eq!(sheet.chosen(), None);
    assert!(drawn(&mut sheet) <= 2 * (fit + 1));
}

#[gpui::test]
fn the_scrollbar_can_be_dragged_to_the_end(cx: &mut TestAppContext) {
    let mut sheet = open(several(2000), cx);
    assert!(sheet.cx.debug_bounds("thumb").is_none(), "it is at rest");
    let focus = sheet.focused();
    sheet.scroll_down(px(10.));
    let (thumb, body) = (sheet.bounds("thumb").center(), sheet.bounds("body"));
    let (left, none) = (MouseButton::Left, Modifiers::default());
    sheet.cx.simulate_mouse_down(thumb, left, none);
    // The pointer leaves the bar and the body on its way.
    let end = point(thumb.x - px(200.), body.bottom() + px(20.));
    sheet.cx.simulate_mouse_move(end, left, none);
    sheet.bounds("video 1999");
    sheet.cx.simulate_mouse_up(end, left, none);
    let there = sheet.scrolled();
    sheet.cx.simulate_mouse_move(thumb, None, none);
    assert_eq!(sheet.scrolled(), there, "it was let go");
    assert_eq!(sheet.focused(), focus);
}

// ---- a fresh offer and messages ---------------------------------------------------

#[gpui::test]
fn a_fresh_offer_keeps_the_choice_that_is_still_there(cx: &mut TestAppContext) {
    let mut sheet = open_with(one(&["a", "b"]), Preset::UpTo(720), cx);
    sheet.click("all formats");
    sheet.click("format 1");
    // The same format, in another place.
    sheet.update(|sheet, cx| sheet.set_offer(one(&["b", "a"]), cx));
    assert_eq!(sheet.chosen(), picked("b"));
    // Still listed, and out of reach.
    let mut barred = one(&["b", "a"]);
    formats(&mut barred)[0].reason = Some(Reason::Protected);
    sheet.update(|sheet, cx| sheet.set_offer(barred, cx));
    let default = Some(Choice::Preset(Preset::UpTo(720)));
    assert_eq!(sheet.chosen(), default);
    sheet.click("format 1");
    assert_eq!(sheet.chosen(), picked("a"));
    sheet.update(|sheet, cx| sheet.set_offer(one(&["c"]), cx));
    assert_eq!(sheet.chosen(), default);
    sheet.keys("down");
    sheet.update(|sheet, cx| sheet.set_offer(one(&["d"]), cx));
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Compatible)));
}

#[gpui::test]
fn a_fresh_offer_keeps_the_ticks(cx: &mut TestAppContext) {
    let mut sheet = open(several(3), cx);
    sheet.keys("tab down space");
    assert_eq!(sheet.chosen(), items(&[1, 2]));
    // One more at the top: it is new, so it is ticked.
    let mut fresh = several(4);
    videos(&mut fresh).rotate_right(1);
    sheet.update(|sheet, cx| sheet.set_offer(fresh, cx));
    assert_eq!(sheet.chosen(), items(&[3, 1, 2]));
}

#[gpui::test]
fn an_expired_link_is_read_again(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    sheet.keys("down enter");
    sheet.events();
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::Expired), cx));
    sheet.keys("enter enter");
    assert_eq!(sheet.events(), [SheetEvent::ReadAgain], "busy after one");
    sheet.update(|sheet, cx| sheet.set_offer(one(&["a"]), cx));
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::UpTo(720))));
}

#[gpui::test]
fn a_smaller_choice_fits_on_a_full_disk(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    let full = Message::NoSpace {
        disk: "Macintosh HD".into(),
        free: 100 * MB,
    };
    sheet.update(|sheet, cx| sheet.set_message(Some(full), cx));
    assert_eq!(sheet.chosen(), None);
    sheet.keys("down");
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::UpTo(720))));
}

#[gpui::test]
fn a_refusal_is_told_when_the_size_is_not_known(cx: &mut TestAppContext) {
    let mut sheet = open_with(one(&["a"]), Preset::Compatible, cx);
    let full = |free| {
        let disk = "Macintosh HD".into();
        Some(Message::NoSpace { disk, free })
    };
    sheet.update(|sheet, cx| sheet.set_message(full(100 * MB), cx));
    assert!(sheet.message().unwrap().contains("Free up some space"));
    assert_eq!(sheet.chosen(), None);
    // Another that is known not to fit, and one that does.
    sheet.keys("up up");
    assert!(sheet.message().unwrap().contains("Free up 42.0 MB"));
    assert_eq!(sheet.chosen(), None);
    sheet.keys("down");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::UpTo(720))));
    // An estimate that was too low.
    sheet.update(|sheet, cx| sheet.set_message(full(70 * MB), cx));
    assert!(sheet.message().unwrap().contains("Free up some space"));
    assert_eq!(sheet.chosen(), None);
    // It can be tried again after something else was chosen.
    sheet.keys("down up");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::UpTo(720))));
}

#[gpui::test]
fn the_known_sizes_of_a_list_count_when_space_is_short(cx: &mut TestAppContext) {
    let mut offer = several(3);
    videos(&mut offer)[2].fits.clear();
    let mut sheet = open(offer, cx);
    let full = Message::NoSpace {
        disk: "Macintosh HD".into(),
        free: MB,
    };
    sheet.update(|sheet, cx| sheet.set_message(Some(full), cx));
    assert!(sheet.message().unwrap().contains("Free up some space"));
    // Two that are known are too many, whatever the third takes.
    sheet.click("video 2");
    assert!(sheet.message().unwrap().contains("Free up 1.00 MB"));
    sheet.click("video 2");
    assert!(sheet.message().unwrap().contains("Free up some space"));
    assert_eq!(sheet.chosen(), None);
    // One and the unknown one may fit.
    sheet.click("video 0");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), items(&[1, 2]));
}

#[gpui::test]
fn a_choice_that_is_refused_says_why_and_nothing_takes_its_place(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a", "b"]), cx);
    let refuse = |sheet: &mut Harness, choice: Choice| {
        sheet.keys("enter");
        let text = "This quality can’t be had. Pick another one.";
        sheet.update(|sheet, cx| sheet.refuse(&choice, Reason::not_offered(), text, cx));
        sheet.events();
        assert_eq!(sheet.message().as_deref(), Some(text));
    };
    refuse(&mut sheet, Choice::Preset(Preset::Best));
    sheet.keys("enter");
    assert_eq!(sheet.events(), [], "nothing is chosen");
    sheet.click("preset 0");
    assert_eq!(sheet.chosen(), None, "it is out of reach");
    // The keys have the first one that can be had, and the message goes.
    sheet.keys("down");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::UpTo(720))));

    sheet.click("all formats");
    sheet.click("format 0");
    refuse(&mut sheet, picked("a").unwrap());
    assert_eq!(sheet.chosen(), None);
    sheet.click("format 1");
    assert_eq!((sheet.message(), sheet.chosen()), (None, picked("b")));

    // The user has gone on to another row before the answer came.
    sheet.keys("enter");
    sheet.click("preset 3");
    let text = "This quality can’t be had. Pick another one.";
    sheet.update(|sheet, cx| {
        sheet.refuse(&picked("b").unwrap(), Reason::not_offered(), text, cx);
    });
    sheet.events();
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), Some(Choice::Preset(Preset::Audio)));
}

#[gpui::test]
fn the_videos_that_are_refused_stay_and_say_why(cx: &mut TestAppContext) {
    let mut sheet = open(several(4), cx);
    let look = |sheet: &mut Harness| {
        sheet.sheet.read_with(sheet.cx, |sheet, _| {
            (sheet.selected(), sheet.primary_label(), sheet.reasons())
        })
    };
    let text = "2 videos can’t be downloaded in this quality. Pick another one.";
    let refused = || vec![(1, Reason::NeedsFfmpeg), (3, Reason::not_reached())];
    // The first is not wanted, and the third has gone on.
    sheet.click("video 0");
    sheet.keys("enter");
    sheet.events();
    sheet.update(|sheet, cx| {
        sheet.keep(&[1, 3], cx);
        sheet.refuse_some(Preset::Best, refused(), text, cx);
    });
    assert_eq!(sheet.message().as_deref(), Some(text));
    let whys = vec![Some(Reason::NeedsFfmpeg), Some(Reason::not_reached())];
    let none = ("0 of 2 selected".to_owned(), "Download".to_owned(), whys);
    assert_eq!(look(&mut sheet), none);
    sheet.keys("enter");
    assert_eq!(sheet.events(), []);

    // Another quality is another matter, and nothing has to be ticked again.
    // The keyboard was in the list, where there is nothing left to do.
    sheet.keys("down");
    assert_eq!(sheet.message(), None);
    let two = "2 of 2 selected".to_owned();
    let free = (two, "Download 2".to_owned(), vec![None, None]);
    assert_eq!(look(&mut sheet), free);
    let lower = Choice::Items {
        items: vec![1, 3],
        preset: Some(Preset::UpTo(720)),
    };
    assert_eq!(sheet.chosen(), Some(lower.clone()));
    sheet.keys("up");
    assert_eq!(look(&mut sheet), none, "they still say it");
    assert_eq!(sheet.message(), None, "that was a while ago");

    // Somebody has gone on to another quality before the answer came.
    sheet.keys("down");
    sheet.update(|sheet, cx| sheet.refuse_some(Preset::Best, refused(), text, cx));
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.chosen(), Some(lower));
}

#[gpui::test]
fn without_ffmpeg_the_settings_are_one_press_away(cx: &mut TestAppContext) {
    let mut sheet = open(one(&["a"]), cx);
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::NeedsFfmpeg), cx));
    assert_eq!(sheet.chosen(), None);
    // Back over the disabled Download.
    sheet.keys("shift-tab space");
    assert_eq!(sheet.events(), [SheetEvent::OpenSettings]);
    sheet.keys("shift-tab shift-tab space");
    assert_eq!(sheet.events(), [SheetEvent::ChangeFolder]);
}

// ---- layout ---------------------------------------------------------------------

#[gpui::test]
fn the_smallest_window_shows_the_presets_and_the_buttons(cx: &mut TestAppContext) {
    let ids: Vec<String> = (0..14).map(|ix| ix.to_string()).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut sheet = open(one(&ids), cx);
    sheet.make_window_smallest();
    // At its tallest.
    sheet.click("all formats");
    sheet.keys("up");
    let whole = sheet.bounds("sheet");
    let (_, window) = WINDOW_MIN;
    assert_eq!(whole.size.height, px(window - SHEET_WINDOW_MARGIN));
    let (header, body, footer) = (
        sheet.bounds("header"),
        sheet.bounds("body"),
        sheet.bounds("footer"),
    );
    assert!(header.top() >= whole.top() && footer.bottom() <= whole.bottom());
    assert_eq!(header.bottom(), body.top());
    assert_eq!(body.bottom(), footer.top());
    assert!(sheet.bounds("quality").top() >= body.top());
    let last = sheet.bounds("preset 3");
    assert_eq!(last.size.height, px(PRESET_ROW_H));
    assert!(last.bottom() <= body.bottom());
    // The body scrolls, and nothing else moves.
    sheet.scroll_down(px(50.));
    assert_eq!(sheet.scrolled(), px(50.));
    assert_eq!(sheet.bounds("header"), header);
    assert_eq!(sheet.bounds("footer"), footer);
}

// ---- the boxes of its states ------------------------------------------------------

/// Where everything stands in the states of the sheet: name, left, top, width
/// and height. A change of the sheet that moves something changes this file.
const BOXES: &str = include_str!("boxes.txt");

/// The parts that every state has, but for the message, the group of the
/// qualities and the thumb.
const FRAME: [&str; 8] = [
    "sheet",
    "header",
    "body",
    "message",
    "quality",
    "footer",
    "remember box",
    "primary",
];

#[gpui::test]
fn every_state_has_its_boxes(cx: &mut TestAppContext) {
    let mut now = Vec::new();
    let mut look = |state: &str, sheet: &mut Harness, rows: &[&'static str]| {
        now.push(format!("== {state}"));
        for name in FRAME.iter().chain(rows) {
            if let Some(at) = sheet.cx.debug_bounds(name) {
                let sides = [at.left(), at.top(), at.size.width, at.size.height];
                let [left, top, width, height] = sides.map(f32::from);
                now.push(format!("{name}: {left} {top} {width} {height}"));
            }
        }
    };
    let presets = [
        "preset 0",
        "radio preset 0",
        "preset 3",
        "radio preset 3",
        "all formats",
    ];
    let table = [
        "preset 0",
        "radio preset 0",
        "format 0",
        "radio format 0",
        "format 1",
        "radio format 1",
        "thumb",
    ];
    let list = [
        "preset 0",
        "radio preset 0",
        "all",
        "check all",
        "video 0",
        "check 0",
        "video 1",
        "check 1",
        "thumb",
    ];

    let mut sheet = open(one(&["a", "b"]), cx);
    look("one video", &mut sheet, &presets);
    sheet.click("all formats");
    look("all its formats", &mut sheet, &table);
    sheet.keys("down down down down");
    look("a format is chosen", &mut sheet, &table);

    let mut offer = one(&["a", "b"]);
    offer.presets[3].reason = Some(Reason::NeedsFfmpeg);
    formats(&mut offer)[1].reason = Some(Reason::Protected);
    let mut sheet = open(offer, cx);
    sheet.click("all formats");
    look("not all is available", &mut sheet, &table);
    look("not all is available, below", &mut sheet, &presets[2..]);

    let mut sheet = open(one(&["a"]), cx);
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::Expired), cx));
    look("with a message", &mut sheet, &presets);

    let mut offer = several(3);
    videos(&mut offer)[1].reason = Some(Reason::Protected);
    let mut sheet = open(offer, cx);
    look("several videos", &mut sheet, &list);
    sheet.click("video 0");
    look("one of them is not ticked", &mut sheet, &list);

    let mut sheet = open(files(3), cx);
    look("files", &mut sheet, &list);

    let mut sheet = open(several(2000), cx);
    sheet.make_window_smallest();
    sheet.scroll_down(px(10.));
    // The window remembers what it drew once: the second video is out of
    // sight now.
    look("smallest window, scrolled", &mut sheet, &list[..6]);
    look("its thumb", &mut sheet, &["thumb"]);
    sheet.scroll_down(px(1_000_000.));
    look(
        "at its end",
        &mut sheet,
        &["video 1999", "check 1999", "thumb"],
    );

    for (now, then) in now.iter().zip(BOXES.lines()) {
        assert_eq!(now, then);
    }
    assert_eq!(now.len(), BOXES.lines().count(), "{}", now.join("\n"));
}

impl Harness<'_> {
    fn scroll_down(&mut self, by: Pixels) {
        let position = self.bounds("body").center();
        self.cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), -by)),
            ..ScrollWheelEvent::default()
        });
    }
}

// ---- where it goes ------------------------------------------------------------

#[gpui::test]
fn the_sheet_says_nothing_of_a_folder_until_it_is_known(cx: &mut TestAppContext) {
    let mut sheet = open_as(
        one(&["a"]),
        Preset::Best,
        |options| options.goes_to = None,
        cx,
    );
    assert!(sheet.cx.debug_bounds("save to").is_none());
    sheet.bounds("Save to");
    assert!(sheet.chosen().is_some(), "it can be used");
    sheet.update(|sheet, cx| sheet.set_goes_to(GoesTo::Several, cx));
    sheet.bounds("Several folders");
    assert!(sheet.cx.debug_bounds("sorted by category").is_none());
}

/// The words are never cut, and the path makes room for them.
#[gpui::test]
fn a_long_folder_and_its_words_fit_the_smallest_window(cx: &mut TestAppContext) {
    let folder = "/Volumes/Media Archive/Conference recordings/2026/Keynotes and talks";
    let sorted = GoesTo::Sorted(folder.into());
    let mut sheet = open_as(
        one(&["a"]),
        Preset::Best,
        |options| options.goes_to = Some(sorted),
        cx,
    );
    sheet.make_window_smallest();
    sheet.cx.run_until_parked();
    let [label, path, words, primary] =
        ["Save to", "save to", "sorted by category", "primary"].map(|name| sheet.bounds(name));
    assert!(label.right() < path.left() && path.right() < words.left());
    assert!(words.right() < primary.left());
    assert!(path.size.width > px(0.));
    // What it says is all there in the tooltip.
    let at = path.center();
    sheet.cx.simulate_mouse_move(at, None, Modifiers::default());
    sheet.cx.executor().advance_clock(Duration::from_secs(1));
    sheet.cx.run_until_parked();
    sheet.bounds("tip /Volumes/Media Archive/Conference recordings/2026/Keynotes and talks");

    // A folder that is picked is one, and stays.
    sheet.update(|sheet, cx| {
        sheet.set_folder("/own".into(), cx);
        sheet.set_goes_to(GoesTo::Folder("/other".into()), cx);
    });
    let goes_to = sheet.sheet.read_with(sheet.cx, |sheet, _| sheet.goes_to());
    assert_eq!(goes_to, Some(GoesTo::Folder("/own".into())));
}
