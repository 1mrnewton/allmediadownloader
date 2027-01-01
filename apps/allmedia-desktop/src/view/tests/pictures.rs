//! The small pictures of the rows and of the sheet, from a page on this
//! machine to the window.

use std::{fs, path::Path};

use allmedia_core::{Picture, PictureFormat, Thumbnail, Url};
use allmedia_extract::Extraction;

use super::{
    choosing::{Site, format, media, open_site},
    *,
};
use crate::{
    theme::{SLOT, SP_12, THUMB},
    view::list::PICTURES_BESIDE,
};

/// A picture that is a little wider than the slot.
fn plain() -> Vec<u8> {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
    fs::read(core.join("allmedia-thumbs/tests/pictures/plain.png")).unwrap()
}

impl Site {
    /// The pages have a video each, and all of them this picture.
    fn offer_with_picture(&self, video: Url, picture: Url) {
        self.set(move |page| {
            let mut info = media(page, vec![format("high", 1080, &video)]);
            info.thumbnails = vec![Thumbnail {
                url: picture.clone(),
                width: Some(640),
                height: Some(360),
            }];
            Ok(Extraction::Media(Box::new(info)))
        });
    }
}

impl Screen<'_> {
    /// Lets the window work until every picture that it wants is there, or
    /// can't be.
    fn until_pictures(&mut self) {
        let end = Instant::now() + PATIENCE;
        let pictures = self.read(|view| view.pictures.clone());
        loop {
            self.cx.run_until_parked();
            if pictures.read_with(self.cx, |pictures, _| pictures.is_settled()) {
                break;
            }
            assert!(Instant::now() < end, "timed out waiting for the pictures");
            thread::sleep(Duration::from_millis(5));
        }
        self.draw_again();
    }

    /// How many pictures the list holds, and their bytes.
    fn held(&mut self) -> (usize, usize) {
        let pictures = self.read(|view| view.pictures.clone());
        pictures.read_with(self.cx, |pictures, _| pictures.held())
    }

    /// How many rows were drawn so far, and how often the window was.
    fn rows_and_frames(&mut self) -> (usize, usize) {
        self.view.read_with(self.cx, |view, cx| {
            (view.rows_drawn.get(), view.content.read(cx).drawn)
        })
    }

    fn file_of_picture(&mut self, id: JobId) -> Option<PathBuf> {
        self.read(|view| view.list.get(id)?.picture().map(Path::to_owned))
    }
}

#[gpui::test]
fn a_row_shows_its_picture_once_it_is_there(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("pictures", cx);
    let video = screen.server.url_for("/high.mp4");
    let picture = screen.server.url_for("/t.png");
    screen.server.add_body("/t.png", plain(), "\"t\"");
    let gate = screen.server.hold("/t.png", 0);
    site.offer_with_picture(video.clone(), picture.clone());

    screen.paste("one");
    let sheet = screen.until_sheet("one");
    let id = screen.until_waits("one");
    let glyph = screen.place("glyph one");
    assert_eq!(glyph.size, size(px(SLOT.0), px(SLOT.1)));
    assert!(!screen.has_drawn("picture one"));
    let heading = screen.place("heading");
    assert!(!sheet.read_with(screen.cx, |sheet, cx| sheet.has_picture(cx)));

    gate.open();
    screen.until("the picture", |view| {
        view.list.get(id).unwrap().picture().is_some()
    });
    screen.until_pictures();
    // gpui finds a place only if it was drawn in one of the last two frames,
    // and the sheet may have had more of them since.
    screen.view.update(screen.cx, |_, cx| cx.notify());
    screen.cx.run_until_parked();
    assert_eq!(screen.place("picture one"), glyph);
    assert_eq!(screen.held().0, 1);
    // The sheet was open before the picture was there, and has it too now.
    assert!(sheet.read_with(screen.cx, |sheet, cx| sheet.has_picture(cx)));
    assert_eq!(
        screen.place("heading").left(),
        heading.left() + px(THUMB.0 + SP_12)
    );

    // After a restart it is there without a request.
    let requests = screen.server.state.requests_to("/t.png").len();
    let ground = screen.quit();
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    assert_eq!(screen.until_waits("one"), id);
    screen.until_pictures();
    assert_eq!(screen.held().0, 1);
    assert!(screen.has_drawn("picture one"));
    let file = screen.file_of_picture(id).unwrap();
    assert_eq!(screen.server.state.requests_to("/t.png").len(), requests);

    // A file that is no picture any more leaves the row its glyph. It is as
    // long as it was, so that nobody can tell from outside.
    let ground = screen.quit();
    let length = fs::metadata(&file).unwrap().len();
    fs::write(&file, vec![b'x'; usize::try_from(length).unwrap()]).unwrap();
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    assert_eq!(screen.until_waits("one"), id);
    screen.a_while();
    screen.until_pictures();
    assert_eq!(screen.held().0, 0);
    assert!(screen.has_drawn("glyph one") && !screen.has_drawn("picture one"));
}

#[gpui::test]
fn a_sheet_for_several_videos_has_no_picture(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("pictures-several", cx);
    let video = screen.server.url_for("/high.mp4");
    let picture = screen.server.url_for("/t.png");
    screen.server.add_body("/t.png", plain(), "\"t\"");
    site.offer_with_picture(video, picture);
    screen.add_together(&site, &["one", "two"], &[]);
    let (sheet, _) = screen.until_shared(2);
    screen.until("the pictures of the rows", |view| {
        view.list.rows().iter().all(|row| row.picture().is_some())
    });
    screen.until_pictures();
    // Both rows have the one file.
    assert_eq!(screen.held().0, 1);
    assert!(screen.has_drawn("picture one") && screen.has_drawn("picture two"));
    assert!(!sheet.read_with(screen.cx, |sheet, cx| sheet.has_picture(cx)));
}

/// What scrolling through a long list took.
#[derive(Debug, Default, PartialEq)]
struct Scrolled {
    /// The most rows that were drawn at once.
    rows: usize,
    /// The most pictures that were held.
    pictures: usize,
    bytes: usize,
}

impl Screen<'_> {
    /// Fills the list, each row with the file of its picture if there are any,
    /// and goes to its end and back in leaps and in small steps.
    fn scroll_through(&mut self, rows: usize, pictures: Option<&Path>) -> Scrolled {
        self.view.update(self.cx, |view, cx| {
            for at in 0..rows {
                let mut details = JobDetails::default();
                details.picture = pictures.map(|folder| Picture {
                    path: folder.join(format!("{at}.png")),
                    format: PictureFormat::Png,
                    width: 33,
                    height: 17,
                });
                view.apply(
                    CoreEvent::Added(JobView {
                        id: JobId::new(),
                        url: format!("https://files.test/{at}.mp4"),
                        name: format!("{at}.mp4"),
                        dest: None,
                        state: JobState::Paused,
                        total: Some(1000),
                        downloaded: 250,
                        created_at: at as i64,
                        details,
                    }),
                    cx,
                );
            }
        });
        let mut most = Scrolled::default();
        let steps = [0., 3., 1., 0.3, 40., 200., 5000., -1., -7., -300., -5000.];
        for step in steps {
            self.wheel(step * ROW_H);
            // While they come, and with all of them there.
            for _ in 0..2 {
                let before = self.rows_and_frames();
                self.draw_again();
                // A picture that comes meanwhile has all of it drawn twice.
                let now = self.rows_and_frames();
                most.rows = most.rows.max((now.0 - before.0) / (now.1 - before.1));
                let (pictures, bytes) = self.held();
                most.pictures = most.pictures.max(pictures);
                most.bytes = most.bytes.max(bytes);
                self.until_pictures();
            }
        }
        most
    }
}

#[gpui::test]
fn only_the_rows_in_sight_hold_a_picture(cx: &mut TestAppContext) {
    const ROWS: usize = 1000;
    let without = open("pictures-none", cx).scroll_through(ROWS, None);
    assert_eq!((without.pictures, without.bytes), (0, 0));

    let mut screen = open("pictures-many", cx);
    let folder = screen.folders.0.data.join("many");
    fs::create_dir(&folder).unwrap();
    for at in 0..ROWS {
        fs::write(folder.join(format!("{at}.png")), plain()).unwrap();
    }
    let with = screen.scroll_through(ROWS, Some(&folder));
    assert_eq!(with.rows, without.rows);
    let list = screen.place("the list").size.height;
    let in_sight = (list / px(ROW_H)).ceil() as usize + 1;
    // And gpui draws one row alone, twice, to measure it.
    assert!(with.rows <= in_sight + 2, "{with:?} of {in_sight}");
    let all = in_sight + 2 * PICTURES_BESIDE;
    assert!(with.pictures <= all, "{with:?} of {all}");
    // Each takes the points of its slot on a fine screen, at most.
    let slot = SLOT.0 * SLOT.1 * 4. * 4.;
    assert!(with.bytes <= all * slot as usize, "{with:?}");

    // A list that shows none of its rows has none.
    screen.view.update(screen.cx, |view, cx| {
        view.set_filter(Filter::Done, cx);
    });
    screen.cx.run_until_parked();
    assert_eq!(screen.held(), (0, 0));
}
