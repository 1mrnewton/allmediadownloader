//! What the sheet offers, against what the core says can be had.

use allmedia_core::{FailureKind, Format, FormatKind, MediaRouter, Offers, Quality};

use super::{
    choosing::{Site, film, format},
    *,
};
use crate::{
    sheet::{Choice, Preset, Reason},
    view::quality,
};

/// "1080p mp4", as the core puts it, in the words of a row.
fn in_words(label: &str) -> String {
    let label = label.split(',').next().unwrap();
    let words = label.split_whitespace().filter(|word| *word != "audio");
    let words = words.map(|word| match word.strip_suffix('p') {
        Some(lines) if lines.parse::<u32>().is_ok() => word.to_owned(),
        _ => word.to_uppercase(),
    });
    words.collect::<Vec<_>>().join(" · ")
}

fn why(kind: FailureKind) -> Reason {
    match kind {
        FailureKind::NeedsFfmpeg => Reason::NeedsFfmpeg,
        FailureKind::Other | FailureKind::FormatGone => Reason::not_offered(),
        kind => panic!("not a reason that is made here: {kind:?}"),
    }
}

/// A picture without a sound and a sound, each a file, and a small file with
/// both.
fn apart(server: &Server) -> Vec<Format> {
    let picture = Format {
        kind: FormatKind::VideoOnly,
        acodec: None,
        ..format("picture", 1080, &server.url_for("/picture.mp4"))
    };
    let sound = Format {
        kind: FormatKind::AudioOnly,
        ext: "m4a".into(),
        vcodec: None,
        height: None,
        ..format("sound", 0, &server.url_for("/sound.m4a"))
    };
    let small = format("small", 360, &server.url_for("/small.mp4"));
    vec![picture, sound, small]
}

#[gpui::test]
fn the_presets_are_those_that_the_core_offers(cx: &mut TestAppContext) {
    // Without any tool, and with those that the app has.
    for (name, tools) in [
        ("offers-bare", Some(MediaRouter::new(Vec::new()))),
        ("offers-tools", None),
    ] {
        let ground = Ground::new(name);
        let site = Site::new(&ground.server);
        let server = &ground.server;
        let whole = |id, height| format(id, height, &server.url_for(&format!("/{id}.mp4")));
        let pages = [
            ("whole", vec![whole("low", 360), whole("high", 1080)]),
            ("apart", apart(server)),
            ("stream", film(server, [1080, 720]).into()),
        ];
        let mut config = site.config(&ground);
        config.media = tools;
        let has_tools = config.media.is_none();
        let mut screen = open_on(ground, config, cx);
        for (page, formats) in pages {
            let ids: Vec<String> = formats.iter().map(|format| format.id.clone()).collect();
            site.offer(formats);
            let id = screen.hand_over(page);
            if page == "stream" && !has_tools {
                // There is nothing to ask about.
                screen.until_state(id, "Needs ffmpeg");
                continue;
            }
            let sheet = screen.until_sheet(page);
            screen.until_told();

            let core = screen.read_core();
            let asked = vec![
                Quality::Best,
                Quality::UpTo(720),
                Quality::Compatible,
                Quality::Selector("ba".into()),
            ];
            assert_eq!(quality::asked(&Quality::Best), asked);
            let offers = wait_for(core.offers(id, asked), PATIENCE).unwrap().unwrap();
            let Offers::Media {
                qualities, formats, ..
            } = offers
            else {
                panic!("a video");
            };
            let said =
                |offered: &Result<allmedia_core::FormatPick, allmedia_core::Failure>| match offered
                {
                    Ok(pick) => (in_words(&pick.label), None),
                    Err(failure) => (String::new(), Some(why(failure.kind))),
                };
            let core_says: Vec<_> = qualities.iter().map(said).collect();
            let (rows, table) = sheet.read_with(screen.cx, |sheet, _| {
                (sheet.presets_said(), sheet.formats_said())
            });
            assert_eq!(rows, core_says, "{page} in {name}");
            assert_eq!(table.len(), ids.len());
            for (id, offered) in ids.iter().zip(&formats) {
                let row = table.iter().find(|row| row.0 == *id).unwrap();
                let of_core = offered.alone.as_ref().err().map(|e| why(e.kind));
                assert_eq!(row.1, of_core, "{id} of {page} in {name}");
            }
            screen.keys("escape");
            screen.until("the sheet to close", |view| !view.choosing.is_open());
        }
    }
}

#[gpui::test]
fn the_sheet_does_not_wait_for_what_the_core_finds_out(cx: &mut TestAppContext) {
    let ground = Ground::new("offers-at-once");
    let whole = ground.server.add_file("/high.mp4", 60_000, "\"v1\"");
    let [track, ..] = film(&ground.server, [360, 240]);
    let gate = ground.server.hold("/film.mpd", 0);
    let high = format("high", 1080, &ground.server.url_for("/high.mp4"));
    let site = Site::with(vec![high, track]);
    let mut config = site.config(&ground);
    config.media = None;
    let mut screen = open_on(ground, config, cx);

    screen.paste("first");
    let sheet = screen.until_sheet("first");
    let first = screen.until_waits("first");
    // The page has told as much.
    let best = |screen: &mut Screen| {
        sheet.read_with(screen.cx, |sheet, _| sheet.presets_said()[0].clone())
    };
    assert_eq!(best(&mut screen), ("1080p · MP4".to_owned(), None));
    assert!(screen.read(|view| view.choosing.is_asking()));
    // A choice does not wait for it either.
    screen.keys("enter");
    assert!(screen.file(first) == *whole);

    // What the user has chosen stays chosen when the word comes.
    screen.paste("second");
    let sheet = screen.until_sheet("second");
    screen.keys("down down");
    let chosen = |screen: &mut Screen| sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    let compatible = Some(Choice::Preset(Preset::Compatible));
    assert_eq!(chosen(&mut screen), compatible);
    assert!(screen.read(|view| view.choosing.is_asking()));
    gate.open();
    screen.until_told();
    assert_eq!(chosen(&mut screen), compatible);
}
