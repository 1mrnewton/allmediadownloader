//! The bundled font registers with the system's own text system, under its
//! family name and in its three weights, and has the OpenType features that
//! the theme asks for. Messages with a name in them fit their two lines in it.
//!
//! This is not a unit test because it cannot be one: gpui builds its
//! platform, and with it the real text system, on the main thread only, and
//! the test harness runs tests on other threads. (gpui's test platform has
//! a text system that takes any bytes and knows no names, so it proves
//! nothing.) This target has no harness: `main` is the test, on the main
//! thread. The app is built and never run, so no window opens.
//!
//! Run on macOS. On Windows and Linux it has not been run.

// The app is a binary without a library, so the modules under test are taken
// from its sources. Their own unit tests are not built here, which
// leaves the helpers of those tests unused.
#[allow(dead_code, unused_imports)]
#[path = "../src/fonts.rs"]
mod fonts;
#[allow(dead_code, unused_imports)]
#[path = "../src/format.rs"]
mod format;
#[allow(dead_code, unused_imports)]
#[path = "../src/theme.rs"]
mod theme;
#[path = "../src/view/ticks.rs"]
mod ticks;

use std::sync::Arc;

use allmedia_core::{CoreError, DiskProblem, Failure, FailureFacts, FailureKind, TorrentProblem};
use gpui::{Application, Font, FontFeatures, FontWeight, LineFragment, TextSystem, font, px};

fn main() {
    // A harness would answer this with its list of tests; there is one.
    if std::env::args().any(|arg| arg == "--list") {
        println!("the_system_registers_the_bundled_font: test");
        println!("hyphens_are_narrow_and_figures_stand_in_columns: test");
        println!("messages_about_a_tick_fit_in_two_lines: test");
        return;
    }

    let text = Application::headless().text_system();
    // A copy of the font installed on this machine would make the name
    // prove nothing, so the test says when that is the case.
    if text
        .all_font_names()
        .iter()
        .any(|name| name == theme::FONT_UI)
    {
        println!(
            "note: a font named {:?} is installed on this system",
            theme::FONT_UI
        );
    }
    assert_eq!(
        fonts::register_in(&text),
        theme::FONT_UI,
        "the bundled font did not register: the app would start in the system's font"
    );
    assert!(
        text.all_font_names()
            .iter()
            .any(|name| name == theme::FONT_UI),
        "{:?} is not among the text system's font names",
        theme::FONT_UI
    );

    // The three weights of the type scale are three faces of that family,
    // so no weight is made up from another.
    let mut faces: Vec<_> = [FontWeight::NORMAL, FontWeight::MEDIUM, FontWeight::SEMIBOLD]
        .into_iter()
        .map(|weight| {
            text.resolve_font(&Font {
                weight,
                ..font(theme::FONT_UI)
            })
        })
        .collect();
    faces.dedup();
    assert_eq!(faces.len(), 3, "the three weights are not three faces");

    println!("test the_system_registers_the_bundled_font ... ok");

    hyphens_are_narrow_and_figures_stand_in_columns(&text);
    println!("test hyphens_are_narrow_and_figures_stand_in_columns ... ok");

    messages_about_a_tick_fit_in_two_lines(&text);
    println!("test messages_about_a_tick_fit_in_two_lines ... ok");
}

fn messages_about_a_tick_fit_in_two_lines(text: &Arc<TextSystem>) {
    use theme::{BORDER, CONTROL_SM, ICON, SP_8, SP_12, TEXT_MD, TOAST_MAX_LINES, TOAST_W};
    // Beside the icon and the button that closes the message.
    let room = TOAST_W - 2. * (BORDER + SP_12) - ICON - CONTROL_SM - 2. * SP_8;
    let ui = Font {
        features: theme::features_ui(),
        ..font(theme::FONT_UI)
    };
    let mut wrapper = text.line_wrapper(ui, px(TEXT_MD.size));
    let mut lines = |said: &str| {
        let line = [LineFragment::text(said)];
        wrapper.wrap_line(&line, px(room)).count() + 1
    };

    let failed = |torrent, disk| {
        let mut facts = FailureFacts::default();
        (facts.torrent, facts.disk) = (torrent, disk);
        CoreError::Failed(Failure {
            kind: FailureKind::Other,
            message: String::new(),
            facts,
        })
    };
    let changed = failed(Some(TorrentProblem::DataDamaged), None);
    let in_the_way = failed(None, Some(DiskProblem::Other));
    let not_now = CoreError::NotAllowed("");
    for (path, name) in [
        ("b.bin", "b.bin"),
        (
            "ubuntu-26.10-desktop-amd64.iso",
            "ubuntu-26.10-desktop-amd64.iso",
        ),
        (
            "Season 1/Big.Buck.Bunny.S01E01.1080p.WEB-DL.H.264.mkv",
            "Big.Buck.Bunny.S01E01.1080p.WEB…",
        ),
        (
            "ONE MORE FOLDER/THE FILM WITH A LONG NAME AND A YEAR 2026.MKV",
            "THE FILM WITH A LONG NAME AND A…",
        ),
    ] {
        let refused = |why, on| ticks::not_ticked(why, path, on).expect("words of its own");
        let about_it = [
            ticks::stays(path),
            refused(&changed, true),
            refused(&changed, false),
            refused(&in_the_way, true),
        ];
        for said in about_it {
            assert!(said.contains(&format!("“{name}”")), "{said}");
            assert!(lines(&said) <= TOAST_MAX_LINES, "{said}");
        }
        assert!(lines(&refused(&not_now, true)) <= TOAST_MAX_LINES);
        // To leave a file out nothing has to be moved.
        assert_eq!(ticks::not_ticked(&in_the_way, path, false), None);
    }
    assert!(lines(ticks::LAST_FILE) <= TOAST_MAX_LINES);

    // Of a name in the widest letters only the end of the message is lost:
    // what has to be read stands before it.
    let wide = "W".repeat(200);
    for (said, first) in [
        (
            ticks::stays(&wide),
            "What there is stays on disk. To go on, tick",
        ),
        (
            ticks::not_ticked(&changed, &wide, true).expect("words of its own"),
            "Files have changed on disk. Still left out:",
        ),
        (
            ticks::not_ticked(&in_the_way, &wide, true).expect("words of its own"),
            "Something is in its place. Move it, then tick",
        ),
    ] {
        assert!(said.starts_with(first), "{said}");
        assert_eq!(lines(first), 1, "{first}");
    }
}

fn hyphens_are_narrow_and_figures_stand_in_columns(text: &Arc<TextSystem>) {
    let width = |line: &str, features: fn() -> FontFeatures| {
        line.chars().map(|c| advance(c, features(), text)).sum()
    };
    let (ui, name, data) = (
        theme::features_ui,
        theme::features_name,
        theme::features_data,
    );
    let columns = theme::features_columns;

    // A link and a path have the hyphens of a name, not those of a figure.
    let narrow: f32 = width("a-b-c", name);
    assert!(same(width("a-b-c", data), narrow));
    assert!(same(width("-", data), width("-", name)));
    assert!(width("-", columns) > width("-", data) + 1.);
    assert!(same(width("-", columns), width("-", ui)));

    // Figures stand under each other in a column, and nowhere else.
    for figure in "0123456789".chars() {
        let figure = figure.to_string();
        assert!(
            same(width(&figure, columns), width("0", columns)),
            "{figure}"
        );
    }
    assert!(width("1", data) + 1. < width("0", data));
    // So these are equally wide. The letters are the same ones in both: the
    // font has no letters of one width, and no feature that makes them so.
    let hashes = [
        "da39a3ee5e6b4b0d3255bfef95601890afd80709",
        "da11a1ee1e1b1b1d1111bfef11111111afd11111",
    ];
    let [first, second] = hashes.map(|hash| width(hash, columns));
    assert_eq!(hashes[0].len(), hashes[1].len());
    assert!(same(first, second), "{first} {second}");
    let [first, second] = hashes.map(|hash| width(hash, data));
    assert!(first > second + 1., "{first} {second}");
    // And so are the addresses of two peers.
    let peers = ["203.0.118.94:51413", "111.1.111.11:11111"];
    let [first, second] = peers.map(|peer| width(peer, columns));
    assert_eq!(peers[0].len(), peers[1].len());
    assert!(same(first, second), "{first} {second}");
    let [first, second] = peers.map(|peer| width(peer, data));
    assert!(first > second + 1., "{first} {second}");

    // The slashed zero is as wide as the other one, so the width says nothing
    // about it: only that it is asked for.
    for features in [data(), columns()] {
        assert!(features.0.contains(&("ss02".to_owned(), 1)));
    }
}

/// Two widths that are the same, but for rounding.
fn same(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

/// How wide a character is when it is shaped with these features, at 100 px.
///
/// gpui shapes a whole line only for a window, and this test has none. Its
/// line wrapper shapes character by character, with the same platform call,
/// and tells the width by where it breaks a line.
fn advance(c: char, features: FontFeatures, text: &Arc<TextSystem>) -> f32 {
    let font = Font {
        features,
        ..font(theme::FONT_UI)
    };
    let mut wrapper = text.line_wrapper(font, px(100.));
    let twice = String::from_iter([c, c]);
    // Two of them fit in one line from twice their width on.
    let (mut less, mut enough) = (0., 1000.);
    while enough - less > 0.01 {
        let room = (less + enough) / 2.;
        let line = [LineFragment::text(&twice)];
        if wrapper.wrap_line(&line, px(room)).next().is_none() {
            enough = room;
        } else {
            less = room;
        }
    }
    enough / 2.
}
