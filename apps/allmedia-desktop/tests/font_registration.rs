//! The bundled font registers with the system's own text system, under its
//! family name and in its three weights.
//!
//! This is not a unit test because it cannot be one: gpui builds its
//! platform, and with it the real text system, on the main thread only, and
//! the test harness runs tests on other threads. (gpui's test platform has
//! a text system that takes any bytes and knows no names, so it proves
//! nothing.) This target has no harness: `main` is the test, on the main
//! thread. The app is built and never run, so no window opens.
//!
//! Run on macOS. On Windows and Linux it has not been run.

// The app is a binary without a library, so the two modules under test are
// taken from its sources. Their own unit tests are not built here, which
// leaves the helpers of those tests unused.
#[allow(dead_code, unused_imports)]
#[path = "../src/fonts.rs"]
mod fonts;
#[allow(unused_imports)]
#[path = "../src/theme.rs"]
mod theme;

use gpui::{Application, Font, FontWeight, font};

fn main() {
    // A harness would answer this with its list of tests; there is one.
    if std::env::args().any(|arg| arg == "--list") {
        println!("the_system_registers_the_bundled_font: test");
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
}
