//! Every place that names a folder names the one that a file really goes to:
//! the sheet, the row, the banner, the empty list and the details.

use allmedia_core::{Format, FormatKind};

use super::{super::choosing::format, *};
use crate::sheet::{Choice, FormatSheet, Preset};

/// A site with a video, and its sound alone.
fn site_with_sound(ground: &Ground) -> Site {
    let link = |path: &str, len| {
        ground.server.add_file(path, len, "\"v1\"");
        ground.server.url_for(path)
    };
    Site::with(vec![
        format("film", 720, &link("/film.mp4", 90_000)),
        Format {
            kind: FormatKind::AudioOnly,
            ext: "m4a".into(),
            vcodec: None,
            height: None,
            ..format("sound", 0, &link("/sound.m4a", 30_000))
        },
    ])
}

/// Goes through the qualities of the sheet with this key to that one.
fn choose(desk: &mut Desk, sheet: &Entity<FormatSheet>, key: &str, preset: Preset) {
    let wanted = Some(Choice::Preset(preset));
    for _ in 0..4 {
        if sheet.read_with(desk.screen.cx, |sheet, _| sheet.chosen()) == wanted {
            return;
        }
        desk.screen.keys(key);
    }
    panic!("the sheet has no {preset:?}");
}

#[gpui::test]
fn the_sheet_names_the_folder_that_the_chosen_file_goes_to(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-sheet");
    let site = site_with_sound(&ground);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    desk.move_less();
    let downloads = desk.screen.folders.0.downloads.clone();
    let [video, audio] = ["Video", "Audio"].map(|name| downloads.join(name));
    let goes_to = |folder: &PathBuf| GoesTo::Folder(folder.clone());

    desk.screen.paste("film");
    let sheet = desk.screen.until_sheet("film");
    let id = desk.screen.until_waits("film");
    desk.screen.until_goes_to(&sheet, &goes_to(&video));
    // There and back, and what is said last is what counts.
    desk.screen.until_told();
    choose(&mut desk, &sheet, "down", Preset::Audio);
    desk.screen.until_goes_to(&sheet, &goes_to(&audio));
    choose(&mut desk, &sheet, "up", Preset::Best);
    desk.screen.until_goes_to(&sheet, &goes_to(&video));
    desk.screen.keys("enter");
    assert_eq!(desk.folder_of(id), video);

    desk.screen.paste("song");
    let sheet = desk.screen.until_sheet("song");
    let id = desk.screen.until_waits("song");
    desk.screen.until_told();
    choose(&mut desk, &sheet, "down", Preset::Audio);
    desk.screen.until_goes_to(&sheet, &goes_to(&audio));
    desk.screen.keys("enter");
    assert_eq!(desk.folder_of(id), audio);
}

#[gpui::test]
fn a_folder_that_was_picked_in_the_sheet_stays_whatever_is_chosen(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-picked");
    let site = site_with_sound(&ground);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    let own = desk.screen.folders.0.data.join("own");
    fs::create_dir_all(&own).unwrap();

    desk.screen.paste("film");
    let sheet = desk.screen.until_sheet("film");
    let id = desk.screen.until_waits("film");
    desk.picks.replace(Some(own.clone()));
    // Past the table's button and the box to the folder's, and back.
    desk.screen.keys("tab tab tab space");
    let picked = GoesTo::Folder(own.clone());
    desk.screen.until_goes_to(&sheet, &picked);
    desk.screen.keys("shift-tab shift-tab shift-tab");
    desk.screen.until_told();
    for (key, preset) in [
        ("down", Preset::Audio),
        ("up", Preset::Best),
        ("down", Preset::Audio),
    ] {
        choose(&mut desk, &sheet, key, preset);
        desk.screen.a_while();
        let shown = sheet.read_with(desk.screen.cx, |sheet, _| sheet.goes_to());
        assert_eq!(shown.as_ref(), Some(&picked), "with {preset:?}");
    }
    desk.screen.keys("enter");
    assert_eq!(desk.folder_of(id), own);
}

/// Several videos that go to different folders have the download folder in
/// common.
#[gpui::test]
fn a_shared_sheet_says_that_its_files_are_sorted(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-shared");
    let site = Site::new(&ground.server);
    let [film, song] = [("/a.mp4", 90_000), ("/b.mp3", 30_000)].map(|(path, len)| {
        ground.server.add_file(path, len, "\"v1\"");
        ground.server.url_for(path)
    });
    site.list(vec![film, song]);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    let downloads = desk.screen.folders.0.downloads.clone();
    desk.screen.paste("list");
    let sheet = desk.screen.until_sheet("A list");
    let both = GoesTo::Sorted(downloads.clone());
    desk.screen.until_goes_to(&sheet, &both);
    desk.screen.place("save to");
}
