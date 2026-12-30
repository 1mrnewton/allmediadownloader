//! Videos that don't exist, as the core would describe them.

use std::{fs, path::Path, sync::Arc};

use allmedia_core::{
    Author, Format, FormatKind, LeftOut, LeftOutReason, MediaInfo, Playlist, PlaylistEntry,
    Protocol, Subtitle, Url,
};
use gpui::Context;

use crate::sheet::{Answers, FormatSheet, Message, Offer, Preset, Reason, Size, Take};

/// A state of the sheet to look at.
pub(crate) struct Sample {
    pub(crate) name: &'static str,
    pub(crate) offer: fn() -> Offer,
    pub(crate) message: fn() -> Option<Message>,
    /// What has become of the sheet by the time it is looked at.
    pub(crate) then: fn(&mut FormatSheet, &mut Context<FormatSheet>),
}

const fn sample(name: &'static str, offer: fn() -> Offer) -> Sample {
    Sample {
        name,
        offer,
        message: || None,
        then: |_, _| {},
    }
}

pub(crate) const SAMPLES: &[Sample] = &[
    sample("formats", formats),
    sample("long", long),
    sample("languages", languages),
    sample("sizes", sizes),
    sample("partly", partly),
    sample("unavailable", unavailable),
    sample("protected", protected),
    sample("batch", batch),
    sample("playlist", || {
        Offer::from_playlist(&playlist(40), &answers())
    }),
    sample("playlist-5000", || {
        Offer::from_playlist(&playlist(5000), &answers())
    }),
    sample("playlist-partly", playlist_partly),
    sample("files", files),
    // Two of the batch were refused, and the others are on their way.
    Sample {
        name: "batch-refused",
        then: |sheet, cx| {
            sheet.keep(&[1, 4], cx);
            sheet.refuse_some(
                Preset::Best,
                vec![(1, Reason::NeedsFfmpeg), (4, Reason::not_reached())],
                "2 videos can’t be downloaded in this quality. The others have started. Pick \
                 another quality.",
                cx,
            );
        },
        ..sample("", batch)
    },
    Sample {
        name: "batch-expired",
        message: || Some(Message::Expired),
        ..sample("", batch)
    },
    Sample {
        name: "needs-ffmpeg",
        message: || Some(Message::NeedsFfmpeg),
        ..sample("", needs_ffmpeg)
    },
    Sample {
        name: "expired",
        message: || Some(Message::Expired),
        ..sample("", formats)
    },
    Sample {
        name: "no-space",
        message: || {
            Some(Message::NoSpace {
                disk: "Macintosh HD".into(),
                free: 90 * MB,
            })
        },
        ..sample("", formats)
    },
    // The best was refused and has no size. For the others it is told how
    // much is missing.
    Sample {
        name: "no-space-unknown",
        message: || {
            Some(Message::NoSpace {
                disk: "Macintosh HD".into(),
                free: 90 * MB,
            })
        },
        ..sample("", || {
            let mut offer = formats();
            offer.presets[0].size = Size::Unknown;
            offer
        })
    },
];

const MB: u64 = 1024 * 1024;
const PRESETS: [Preset; 4] = [
    Preset::Best,
    Preset::UpTo(720),
    Preset::Compatible,
    Preset::Audio,
];

// ---- one video ------------------------------------------------------------------

/// Fourteen formats, a picture, and a sound in one language.
fn formats() -> Offer {
    let mut offer = one(&talk());
    offer.caught_in = Some("Chrome".into());
    offer.picture = Some(picture());
    offer
}

fn long() -> Offer {
    let mut info = talk();
    info.title = "How we moved four hundred services to one build system without stopping a \
                  single release, and everything that went wrong on the way there, told by the \
                  people who had to fix it at three in the morning"
        .into();
    info.uploader = author("The Conference on Very Large Systems and Those Who Look After Them");
    info.webpage_url = url("https://recordings.archive.conference.example.com/watch/1");
    for format in &mut info.formats {
        format.ext = "matroska-with-attachments".into();
        format.tbr_kbps = format.tbr_kbps.map(|kbps| kbps * 20);
        format.filesize = format.filesize.map(|size| size * 900);
    }
    let mut offer = one(&info);
    offer.caught_in = Some("Chrome".into());
    offer.picture = Some(picture());
    offer
}

fn languages() -> Offer {
    let mut info = talk();
    info.formats
        .retain(|format| format.kind == FormatKind::VideoOnly);
    for (lang, note) in [
        ("en", "original"),
        ("fr", ""),
        ("pt-BR", ""),
        ("tw", ""),
        ("zh-Hant-HK", ""),
        ("zh-Hant-TW", ""),
    ] {
        let mut format = sound(lang, "m4a", "mp4a.40.2", 128);
        format.language = Some(lang.into());
        format.note = Some(note.into());
        info.formats.push(format);
    }
    let subtitle = |lang: &str, auto_generated| Subtitle {
        lang: lang.into(),
        url: url("https://cdn.example.com/s.vtt"),
        ext: "vtt".into(),
        auto_generated,
    };
    info.subtitles = vec![
        subtitle("en", false),
        subtitle("fr", false),
        subtitle("en", true),
    ];
    one(&info)
}

/// Exact, estimated and unknown sizes, and no picture.
fn sizes() -> Offer {
    let mut info = talk();
    for (ix, format) in info.formats.iter_mut().enumerate() {
        if ix % 3 != 0 {
            format.filesize = None;
        }
        if ix % 3 == 2 {
            format.tbr_kbps = None;
        }
    }
    info.uploader = None;
    one(&info)
}

/// Some rows can be chosen and some can't, each for its own reason.
fn partly() -> Offer {
    let info = talk();
    let answers = Answers {
        presets: &PRESETS,
        takes: &|info, preset| match preset {
            Preset::Best => Take::Nothing(Reason::NeedsFfmpeg),
            Preset::Audio => Take::Nothing(Reason::not_offered()),
            preset => takes(info, preset),
        },
        reason: &|format| match (format.kind, format.ext.as_str()) {
            (FormatKind::VideoOnly, "webm") => Some(Reason::NeedsFfmpeg),
            (FormatKind::AudioOnly, "webm") => Some(Reason::Other("Members only".into())),
            _ => None,
        },
    };
    Offer::from_media(&info, &answers)
}

fn unavailable() -> Offer {
    let answers = Answers {
        presets: &PRESETS,
        takes: &|_, _| Take::Nothing(Reason::not_offered()),
        reason: &|_| Some(Reason::Other("Members only".into())),
    };
    Offer::from_media(&talk(), &answers)
}

fn needs_ffmpeg() -> Offer {
    let answers = Answers {
        presets: &PRESETS,
        takes: &|_, _| Take::Nothing(Reason::NeedsFfmpeg),
        reason: &|_| Some(Reason::NeedsFfmpeg),
    };
    Offer::from_media(&talk(), &answers)
}

fn protected() -> Offer {
    let mut info = talk();
    info.drm = true;
    one(&info)
}

fn one(info: &MediaInfo) -> Offer {
    Offer::from_media(info, &answers())
}

fn answers() -> Answers<'static> {
    Answers {
        presets: &PRESETS,
        takes: &takes,
        reason: &|_| None,
    }
}

/// A simple stand-in for the core's selectors.
fn takes(info: &MediaInfo, preset: Preset) -> Take {
    let best = |fits: &dyn Fn(&Format) -> bool| {
        let fitting = info.formats.iter().filter(|format| fits(format));
        fitting.max_by_key(|format| (format.height, format.tbr_kbps))
    };
    let sound = best(&|f| f.kind == FormatKind::AudioOnly && f.ext != "webm");
    let picture = match preset {
        Preset::Best => best(&|f| f.kind == FormatKind::VideoOnly),
        Preset::UpTo(lines) => {
            best(&|f| f.kind == FormatKind::VideoOnly && f.height <= Some(lines))
        }
        Preset::Compatible => best(&|f| f.kind == FormatKind::Muxed),
        Preset::Audio => None,
    };
    let takes: Vec<&Format> = match (preset, picture) {
        (Preset::Audio, _) => sound.into_iter().collect(),
        (_, None) => Vec::new(),
        (_, Some(whole)) if whole.kind == FormatKind::Muxed => vec![whole],
        (_, Some(picture)) => std::iter::once(picture).chain(sound).collect(),
    };
    if takes.is_empty() {
        return Take::Nothing(Reason::not_offered());
    }
    Take::Formats {
        ids: takes.iter().map(|format| format.id.clone()).collect(),
        container: None,
    }
}

// ---- several videos ---------------------------------------------------------------

/// Links from three sites. One leads to a video under protection, and one
/// has no sound of its own.
fn batch() -> Offer {
    let links = [
        ("https://youtube.com/1", "What a scheduler does all day"),
        ("https://x.com/2", "The queue, explained with cups"),
        ("https://vimeo.com/3", "Reading a flame graph"),
        ("https://x.com/4", "Three ways to say no to a request"),
        ("https://youtube.com/5", "Backpressure in one drawing"),
    ];
    let mut infos: Vec<MediaInfo> = links
        .iter()
        .map(|(link, title)| {
            let mut info = talk();
            info.webpage_url = url(link);
            info.title = (*title).into();
            info
        })
        .collect();
    infos[3].drm = true;
    infos[2]
        .formats
        .retain(|format| format.kind != FormatKind::AudioOnly);
    let offers: Vec<Offer> = infos.iter().map(one).collect();
    Offer::from_batch(offers.iter().map(|offer| (String::new(), offer)))
}

fn playlist(count: usize) -> Playlist {
    const TITLES: [&str; 5] = [
        "Opening words",
        "What we learned from a year of failed deploys",
        "A long talk with a title that does not fit into the row it stands in, whatever the \
         size of the window",
        "Lightning talks",
        "Questions and answers",
    ];
    let entries = (0..count).map(|ix| {
        let mut info = talk();
        info.id = ix.to_string();
        info.title = TITLES[ix % TITLES.len()].into();
        info.duration_ms = Some(90_000 + ix as u64 * 97_000 % 5_000_000);
        PlaylistEntry::Media(Box::new(info))
    });
    Playlist {
        extractor: "example".into(),
        id: "p".into(),
        title: Some("All talks of the autumn conference".into()),
        webpage_url: url("https://example.com/list"),
        entries: entries.collect(),
        left_out: vec![],
    }
}

/// Some can't be had, for every reason there is.
fn playlist_partly() -> Offer {
    let mut list = playlist(12);
    if let Some(PlaylistEntry::Media(info)) = list.entries.get_mut(1) {
        info.drm = true;
    }
    if let Some(PlaylistEntry::Media(info)) = list.entries.get_mut(2) {
        info.formats.clear();
    }
    // Known by its link alone.
    list.entries[4] = PlaylistEntry::link(url(
        "https://recordings.archive.conference.example.com/2026/keynotes/closing.html",
    ));
    let whys = [
        LeftOutReason::Protected,
        LeftOutReason::NoAnswer,
        LeftOutReason::Refused,
        LeftOutReason::Gone,
        LeftOutReason::Other,
    ];
    let gone = whys.into_iter().enumerate();
    list.left_out = gone
        .map(|(ix, why)| LeftOut::new(format!("gone-{ix}"), 4 + 2 * ix, why, "left out"))
        .collect();
    Offer::from_playlist(&list, &answers())
}

/// A shared folder. The first links have no names of files, the last ones say
/// it in their query, and one name is too long for its row.
fn files() -> Offer {
    let mut list = playlist(0);
    list.title = Some("Conference recordings".into());
    let links = [
        "https://drive.google.com/file/d/1SampleSampleSampleSampleSample01/view",
        "https://drive.google.com/file/d/1SampleSampleSampleSampleSample02/view",
        "https://www.mediafire.com/file/abcdef12345ghij/Notes_%26_drafts.tar.gz/file",
        "https://a.example/monday/slides.pdf",
        "https://a.example/tuesday/slides.pdf",
        "https://a.example/keeping-a-queue-fair-when-everybody-is-in-a-hurry-2160p-master.mkv",
        "https://onedrive.live.com/?cid=0123456789ABCDEF&id=0123456789ABCDEF%21s0000000000000002&redeem=aHR0",
        "https://onedrive.live.com/?cid=0123456789ABCDEF&id=0123456789ABCDEF%21s0000000000000003&redeem=aHR0",
    ];
    let entries = links.map(|link| PlaylistEntry::link(url(link)));
    list.entries = entries.to_vec();
    let answers = Answers {
        presets: &[],
        ..answers()
    };
    Offer::from_playlist(&list, &answers)
}

// ---- parts ------------------------------------------------------------------------

/// A talk of 12:48 in fourteen formats.
fn talk() -> MediaInfo {
    let mut formats = vec![
        whole(720, 1800),
        whole(360, 600),
        sound("a1", "m4a", "mp4a.40.2", 128),
        sound("a2", "m4a", "mp4a.40.5", 48),
        sound("a3", "webm", "opus", 160),
        sound("a4", "webm", "opus", 64),
    ];
    for (height, fps, kbps) in [
        (2160, 30., 16_000),
        (1080, 60., 4500),
        (720, 30., 1500),
        (480, 30., 800),
    ] {
        formats.push(silent(height, fps, "mp4", "avc1.640028", kbps));
        formats.push(silent(height, fps, "webm", "vp09.00.40.08", kbps * 3 / 4));
    }
    MediaInfo {
        extractor: "example".into(),
        id: "1".into(),
        title: "Keeping a queue fair when everybody is in a hurry".into(),
        webpage_url: url("https://www.youtube.com/watch"),
        uploader: author("Systems Weekly"),
        description: None,
        timestamp: None,
        duration_ms: Some(768_000),
        thumbnails: Vec::new(),
        formats,
        subtitles: Vec::new(),
        http_headers: Default::default(),
        drm: false,
        is_live: false,
        left_out: vec![],
    }
}

fn whole(height: u32, kbps: u32) -> Format {
    Format {
        id: format!("whole-{height}"),
        kind: FormatKind::Muxed,
        protocol: Protocol::Http,
        url: url("https://cdn.example.com/v"),
        track: None,
        ext: "mp4".into(),
        vcodec: Some("avc1.640028".into()),
        acodec: Some("mp4a.40.2".into()),
        width: Some(height * 16 / 9),
        height: Some(height),
        fps: Some(30.),
        tbr_kbps: Some(kbps),
        filesize: Some(u64::from(kbps) * 96_000),
        language: None,
        note: None,
        http_headers: Default::default(),
    }
}

fn silent(height: u32, fps: f32, ext: &str, vcodec: &str, kbps: u32) -> Format {
    Format {
        id: format!("{ext}-{height}"),
        kind: FormatKind::VideoOnly,
        ext: ext.into(),
        vcodec: Some(vcodec.into()),
        acodec: None,
        fps: Some(fps),
        ..whole(height, kbps)
    }
}

fn sound(id: &str, ext: &str, acodec: &str, kbps: u32) -> Format {
    Format {
        id: id.into(),
        kind: FormatKind::AudioOnly,
        ext: ext.into(),
        vcodec: None,
        acodec: Some(acodec.into()),
        width: None,
        height: None,
        fps: None,
        ..whole(0, kbps)
    }
}

fn author(name: &str) -> Option<Author> {
    Some(Author {
        name: name.into(),
        id: None,
        url: None,
    })
}

fn url(link: &str) -> Url {
    Url::parse(link).expect("the links here are written by hand")
}

/// Hills under an evening sky, twice the size of the thumbnail and a little
/// taller, so that it has to be cut to its shape.
fn picture() -> Arc<Path> {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 144;
    const HEADER: u32 = 54;
    let bytes_of = WIDTH * HEIGHT * 3;
    let mut bmp = b"BM".to_vec();
    for word in [
        HEADER + bytes_of,
        0,
        HEADER,
        40,
        WIDTH,
        HEIGHT,
        1 | 24 << 16,
        0,
    ] {
        bmp.extend(word.to_le_bytes());
    }
    for word in [bytes_of, 2835, 2835, 0, 0] {
        bmp.extend(word.to_le_bytes());
    }
    // From the bottom up, blue first.
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let hill =
                |height: f32, wide: f32, at: f32| height + 14. * ((x as f32 - at) / wide).cos();
            let up = y as f32;
            let pixel = if up < hill(40., 23., 10.) {
                [52, 58, 38]
            } else if up < hill(66., 31., 90.) {
                [92, 88, 64]
            } else {
                let light = (y * 60 / HEIGHT) as u8;
                [190 - light / 2, 186, 210 - light]
            };
            bmp.extend(pixel);
        }
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let file = target.join("format_sheet.bmp");
    fs::write(&file, bmp).expect("the target folder is there: this was built in it");
    file.into()
}
