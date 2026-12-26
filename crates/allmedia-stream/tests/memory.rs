//! How much memory a hostile playlist or manifest can make a plan or a fetch
//! use at the default limits.
//!
//! Each case is a playlist built to take as much as the limits let through.
//! It is read in a process of its own, so that the system's count of that
//! process's largest size is the answer, with nothing else in it.

#![cfg(any(target_os = "macos", target_os = "linux"))]
#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, process::Command, sync::Arc};

use allmedia_stream::{FetchOptions, Limits, StreamError, StreamRequest, Url, dash, fetch, plan};
use support::{Reply, Server, playlist};

const MB: u64 = 1_000_000;
/// The bound the README states. The largest case comes to 195 MB, and a little
/// more or less from one run to the next.
const MOST: u64 = 220 * MB;
/// The default of `Limits::max_resolved_bytes`.
const BUDGET: usize = 64 * 1024 * 1024;

/// The process under measurement. Does nothing unless a test here started
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "started by the other test in this file"]
async fn measured() {
    let Ok(link) = std::env::var("MEMORY_TEST_LINK") else {
        return;
    };
    let request = StreamRequest::new(Url::parse(&link).unwrap());
    let is_dash = link.ends_with(".mpd");
    let result = match std::env::var("MEMORY_TEST_FOLDER") {
        Err(_) if is_dash => dash::plan(&support::net(), &request, &Limits::default())
            .await
            .map(|_| ()),
        Ok(folder) if is_dash => {
            let (net, folder) = (support::net(), PathBuf::from(folder));
            dash::fetch(&net, &request, "v", &folder, &FetchOptions::default())
                .await
                .map(|_| ())
        }
        Err(_) => plan(&support::net(), &request, &Limits::default())
            .await
            .map(|_| ()),
        Ok(folder) => {
            let folder = PathBuf::from(folder);
            fetch(&support::net(), &request, &folder, &FetchOptions::default())
                .await
                .map(|_| ())
        }
    };
    match result {
        Ok(()) => println!("ended: planned"),
        // The server refuses every piece: all of the fetch's lists exist by
        // then, and 100 000 downloads are spared.
        Err(StreamError::Expired { piece: Some(_), .. }) => println!("ended: expired"),
        Err(error) => println!("ended: {error}"),
    }
    #[cfg(target_os = "linux")]
    println!("{}", std::fs::read_to_string("/proc/self/status").unwrap());
}

/// Runs [`measured`] and returns how it ended and its largest size in bytes.
fn measure(link: &Url, folder: Option<&PathBuf>) -> (String, u64) {
    let test = std::env::current_exe().unwrap();
    let mut command = if cfg!(target_os = "macos") {
        let mut time = Command::new("/usr/bin/time");
        time.arg("-l").arg(test);
        time
    } else {
        Command::new(test)
    };
    command
        .args(["--exact", "measured", "--ignored", "--nocapture"])
        .env("MEMORY_TEST_LINK", link.as_str());
    if let Some(folder) = folder {
        command.env("MEMORY_TEST_FOLDER", folder);
    }
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    let number = |line: &str| -> Option<u64> {
        line.split_whitespace()
            .find_map(|word| word.parse::<u64>().ok())
    };
    let size = text.lines().find_map(|line| {
        if line.contains("maximum resident set size") {
            return number(line);
        }
        // In units of 1024 bytes.
        line.starts_with("VmHWM:")
            .then(|| number(line))?
            .map(|size| size * 1024)
    });
    let ended = text
        .lines()
        .find_map(|line| line.split_once("ended: "))
        .map(|(_, how)| how.to_owned());
    match (ended, size) {
        (Some(ended), Some(size)) => (ended, size),
        _ => panic!("nothing was measured:\n{text}"),
    }
}

/// A media playlist with `lines` for every one of `count` segments.
fn media(count: usize, lines: impl Fn(usize) -> String) -> String {
    let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:6\n");
    for index in 0..count {
        text.push_str(&lines(index));
    }
    text + "#EXT-X-ENDLIST\n"
}

/// The playlists, with the length of the address each is served at.
fn cases() -> Vec<(&'static str, usize, Vec<u8>)> {
    const SEGMENTS: usize = 100_000;
    let whole = media(SEGMENTS, |i| format!("#EXTINF:6,\ns{i:05}\n"));
    let parts = media(SEGMENTS, |i| {
        format!("#EXTINF:6,\n#EXT-X-BYTERANGE:9@0\ns{i:05}\n")
    });
    let keys = media(SEGMENTS, |i| {
        format!("#EXT-X-KEY:METHOD=AES-128,URI=\"k{i:05}\"\n#EXTINF:6,\ns{i:05}\n")
    });
    // Eight keys in force at once, all of them new for every segment.
    let many_keys = media(20_000, |i| {
        let mut lines = String::new();
        for format in 0..8 {
            lines.push_str(&format!(
                "#EXT-X-KEY:METHOD=AES-128,KEYFORMAT=\"{format}\",URI=\"{i}\"\n"
            ));
        }
        lines + &format!("#EXTINF:6,\ns{i:05}\n")
    });
    let titles = media(SEGMENTS, |i| {
        format!("#EXTINF:6,{}\ns{i:05}\n", "t".repeat(140))
    });
    // Bytes that are no text: three for each once read, nine once in a link.
    let mut binary = b"#EXTM3U\n".to_vec();
    for _ in 0..SEGMENTS {
        binary.extend_from_slice(b"#EXTINF:6,\n");
        binary.extend_from_slice(&[0xff; 20]);
        binary.push(b'\n');
    }
    binary.extend_from_slice(b"#EXT-X-ENDLIST\n");
    let mut binary_titles = b"#EXTM3U\n".to_vec();
    for index in 0..SEGMENTS {
        binary_titles.extend_from_slice(b"#EXTINF:6,");
        binary_titles.extend_from_slice(&[0xff; 60]);
        binary_titles.extend_from_slice(format!("\ns{index:05}\n").as_bytes());
    }
    binary_titles.extend_from_slice(b"#EXT-X-ENDLIST\n");
    let mut master = String::from("#EXTM3U\n");
    for index in 0..9_999 {
        master.push_str(&format!("#EXT-X-STREAM-INF:BANDWIDTH=1\nv{index:04}\n"));
    }
    let codecs = format!(
        "#EXTM3U\n#EXT-X-STREAM-INF:CODECS=\"{}\"\nv\n",
        "a,".repeat(1_250_000)
    );
    // One byte more than the playlist's own file name: the link's text no
    // longer fits where the address was, and grows to twice its size.
    let longer = media(SEGMENTS, |i| format!("#EXTINF:6,\ns{i:010}\n"));
    let longer_parts = media(SEGMENTS, |i| {
        format!("#EXTINF:6,\n#EXT-X-BYTERANGE:9@0\ns{i:010}\n")
    });
    // Host names in signs that stand for several letters: four bytes of text
    // are seventeen in the link. Once as many links as there may be, once as
    // links as long as one may be. The first pieces are on the test's own
    // server, and its refusal ends the fetch before any of these names is
    // looked up.
    let hosts = media(SEGMENTS, |i| {
        if i < 100 {
            return format!("#EXTINF:6,\ns{i:05}\n");
        }
        let (host, path) = ("\u{3316}.".repeat(2), "p".repeat(80));
        format!("#EXTINF:6,\n//{host}/{path}\n")
    });
    let mut host_keys = String::from("#EXTM3U\n");
    for _ in 0..1_170 {
        let (host, path) = ("\u{3316}.".repeat(200), "p".repeat(7_380));
        host_keys.push_str(&format!(
            "#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"//{host}/{path}\"\n"
        ));
    }
    let attributes = format!(
        "#EXTM3U\n#EXT-X-MAP:URI=\"i\",{}\n#EXTINF:6,\ns\n#EXT-X-ENDLIST\n",
        "A=,".repeat(950_000)
    );
    vec![
        ("whole files", 300, whole.into()),
        ("parts of files", 137, parts.into()),
        ("a key for every segment", 95, keys.into()),
        ("eight keys for every segment", 69, many_keys.into()),
        ("long titles", 161, titles.into()),
        ("bytes that are no text", 73, binary),
        ("titles that are no text", 121, binary_titles),
        ("a master playlist", 3_210, master.into()),
        ("a list of codecs", 100, codecs.into()),
        ("a list of attributes", 100, attributes.into()),
        ("whole files with longer names", 290, longer.into()),
        ("parts of files with longer names", 129, longer_parts.into()),
        ("host names that grow", 100, hosts.into()),
        ("keys at host names that grow", 100, host_keys.into()),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plan_and_a_fetch_at_the_default_limits_stay_in_bounds() {
    for (name, address, body) in cases() {
        let body = Arc::new(body);
        let server = Server::start({
            let body = Arc::clone(&body);
            move |request| {
                if request.path().ends_with("/index.m3u8") {
                    Reply {
                        body: body.to_vec(),
                        ..playlist("")
                    }
                } else {
                    Reply::status(403)
                }
            }
        })
        .await;
        let around = server.url("/").as_str().len() + "/index.m3u8".len();
        let link = server.url(&format!("/{}/index.m3u8", "d".repeat(address - around)));
        assert_eq!(link.as_str().len(), address);

        let planned = {
            let link = link.clone();
            tokio::task::spawn_blocking(move || measure(&link, None))
        };
        let (ended, size) = planned.await.unwrap();
        println!("{name}: plan {ended}, {} MB", size / MB);
        // Some end in a refusal after parsing (eight key formats read as
        // DRM). None may end in the limit, which would measure nothing.
        assert!(!ended.contains("written out"), "{name}: past the limit");
        assert!(size < MOST, "{name}: a plan took {size} bytes");

        // The case is as large as the limits allow: a tenth more is refused.
        let tighter = Limits {
            max_resolved_bytes: (BUDGET - BUDGET / 10) as u64,
            ..Limits::default()
        };
        let result = plan(&support::net(), &StreamRequest::new(link.clone()), &tighter).await;
        assert!(
            matches!(result, Err(StreamError::LinksTooLarge { .. })),
            "{name}: far from the limit"
        );

        let folder = support::folder("memory");
        let fetched = {
            let folder = folder.clone();
            tokio::task::spawn_blocking(move || measure(&link, Some(&folder)))
        };
        let (ended, size) = fetched.await.unwrap();
        println!("{name}: fetch {ended}, {} MB", size / MB);
        assert!(size < MOST, "{name}: a fetch took {size} bytes");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

/// One link as long as a playlist may be. Written out it would be four times
/// as long, and turning such a name into letters takes more still.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_as_long_as_a_playlist_is_refused_before_it_is_written_out() {
    const LENGTH: usize = 16_000_000;
    let host = |label: &str, length: usize| format!("//{}", label.repeat(length / label.len()));
    let line = |label: &str| media(1, |_| format!("#EXTINF:6,\n{}\n", host(label, LENGTH)));
    let third = host("\u{3316}.", LENGTH / 3);
    let cases = [
        ("one line", line("\u{3316}.")),
        ("one line of another sign", line("\u{337f}.")),
        ("one line of umlauts", line("\u{fc}.")),
        (
            "three lines",
            media(3, |_| format!("#EXTINF:6,\n{third}\n")),
        ),
        (
            "a key",
            format!(
                "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"{}\"\n",
                host("\u{3316}.", LENGTH)
            ),
        ),
    ];
    for (name, text) in cases {
        let server = Server::start(move |_| playlist(&text)).await;
        let link = server.url("/index.m3u8");
        let planned = tokio::task::spawn_blocking(move || measure(&link, None));
        let (ended, size) = planned.await.unwrap();
        println!("{name}: {ended}, {} MB", size / MB);
        assert!(ended.starts_with("the link on line "), "{name}: {ended}");
        assert!(size < MOST / 2, "{name}: a plan took {size} bytes");
    }
}

/// DASH manifests that use the limits up, with the length of the address each
/// is served at. All have the track `v`.
fn manifests() -> Vec<(&'static str, usize, String)> {
    const SEGMENTS: usize = 100_000;
    let whole = |inside: &str| {
        format!("<MPD mediaPresentationDuration='PT{SEGMENTS}S'><Period>{inside}</Period></MPD>")
    };
    let set = |inside: &str| {
        whole(&format!(
            "<AdaptationSet mimeType='video/mp4'>{inside}</AdaptationSet>"
        ))
    };
    let track = |inside: &str| set(&format!("<Representation id='v'>{inside}</Representation>"));
    let others = |count: usize, inside: &str| {
        let others = (0..count)
            .map(|index| format!("<Representation id='r{index}'>{inside}</Representation>"));
        format!(
            "<Representation id='v'>{inside}</Representation>{}",
            others.collect::<String>()
        )
    };
    let template = "<SegmentTemplate media='$Number%09d$' duration='1'/>";
    let list = "<SegmentURL media='s' mediaRange='1-2'/>".repeat(SEGMENTS);
    let runs = "<S d='1'/>".repeat(SEGMENTS);
    let few_runs = "<S d='1'/>".repeat(46);
    let codecs = vec!["a".repeat(60); 16].join(",");
    // Both limits of the parser used up: elements, and attributes on them.
    // A value with an entity in it is copied out of the text.
    let elements = "<x a='&lt;' b='&lt;'/>".repeat(499_900);
    // Segments take more than elements nobody asks for: each is listed, too.
    let part = "<SegmentURL media='&lt;' mediaRange='1-2'/>";
    let lists = {
        let list = |count: usize| format!("<SegmentList>{}</SegmentList>", part.repeat(count));
        let track = |id: &str, count: usize| {
            format!("<Representation id='{id}'>{}</Representation>", list(count))
        };
        let others = ["r1", "r2"].map(|id| track(id, 99_000)).concat();
        track("v", 99_000) + &others
    };
    vec![
        ("a template", 330, track(template)),
        (
            "a list",
            330,
            track(&format!("<SegmentList>{list}</SegmentList>")),
        ),
        (
            "a timeline",
            330,
            track(&format!(
                "<SegmentTemplate media='$Time$'><SegmentTimeline>{runs}</SegmentTimeline></SegmentTemplate>"
            )),
        ),
        (
            "an address for every track",
            1_050,
            set(&others(9_990, "<BaseURL>v</BaseURL>")),
        ),
        (
            "a timeline for every track",
            300,
            set(&others(
                9_990,
                &format!(
                    "<SegmentTemplate media='$Time$'><SegmentTimeline>{few_runs}</SegmentTimeline></SegmentTemplate>"
                ),
            )),
        ),
        (
            "codecs for every track",
            300,
            whole(&format!(
                "<AdaptationSet mimeType='video/mp4' codecs='{codecs}'>{template}{}</AdaptationSet>",
                others(9_990, "")
            )),
        ),
        (
            "elements and attributes",
            300,
            track(&format!("{elements}{template}")),
        ),
        ("a list for every track", 300, set(&lists)),
        (
            "text",
            300,
            track(&format!("<x>{}</x>{template}", "&amp;".repeat(3_300_000))),
        ),
    ]
}

/// As many bytes as a manifest may have, as it is sent and as text.
const LONGEST: usize = 16 * 1024 * 1024;

const WINDOWS: &str = "<?xml version='1.0' encoding='windows-1252'?>";
/// The euro sign in windows-1252: one byte, and three in the text made of it.
const EURO: u8 = 0x80;

/// How long the text of these bytes is.
fn text_length(bytes: &[u8]) -> usize {
    bytes.len() + 2 * bytes.iter().filter(|byte| **byte == EURO).count()
}

/// A manifest in windows-1252 with the track `v`. In front of the track stands
/// `head`, then `inside`, and then `again` as often as the text has room for
/// it.
fn euros(head: &str, inside: &[u8], again: &[u8]) -> Vec<u8> {
    let template = "<SegmentTemplate media='$Number%09d$' duration='1'/>";
    euros_before(template, head, inside, again)
}

/// The same with this description of the segments.
fn euros_before(segments: &str, head: &str, inside: &[u8], again: &[u8]) -> Vec<u8> {
    let head = format!("{WINDOWS}<MPD mediaPresentationDuration='PT100000S'><Period>{head}");
    let tail = format!(
        "<AdaptationSet mimeType='video/mp4'><Representation id='v'>{segments}\
         </Representation></AdaptationSet></Period></MPD>"
    );
    let mut body = [head.as_bytes(), inside].concat();
    let left = LONGEST.saturating_sub(text_length(&body) + tail.len());
    body.extend(again.repeat(left / text_length(again)));
    body.extend(tail.as_bytes());
    body
}

/// One long address and one template for everything, `inside` once and `junk`
/// 489 000 times: elements that are of no use, but have to be read. All of the
/// short texts in them have an `&`, and so are copied.
fn beside_an_address(declaration: &str, letters: usize, inside: &str, junk: &str) -> Vec<u8> {
    let address = "b".repeat(letters);
    format!(
        "{declaration}<MPD mediaPresentationDuration='PT100000S'><BaseURL>{address}/v</BaseURL>\
         <Period><SegmentTemplate media='$Number$' initialization='i' duration='1'/>{inside}{}",
        junk.repeat(489_000)
    )
    .into_bytes()
}

/// 9 900 encodings of one set, and then more periods than there may be.
fn many_periods(declaration: &str, text: &[u8]) -> Vec<u8> {
    let encodings = (0..9_900).map(|index| format!("<Representation id='r{index}'/>"));
    let set = format!(
        "<AdaptationSet>{}</AdaptationSet></Period>",
        encodings.collect::<String>()
    );
    let mut body = beside_an_address(declaration, 4_090, &set, "<Period a='&' b='&'>&</Period>");
    let first = body
        .windows(12)
        .position(|part| part == b"<Period a='&")
        .unwrap();
    body.splice(
        first..first,
        [b"<Period><x>", text, b"</x></Period>"].concat(),
    );
    body.extend(b"</MPD>");
    body
}

/// 4 900 sets with one encoding each, one sign outside ASCII, and the track `v`
/// with an address of its own.
fn many_sets(letters: usize) -> Vec<u8> {
    let sets = (0..4_900)
        .map(|index| format!("<AdaptationSet><Representation id='r{index}'/></AdaptationSet>"));
    let sets: String = sets.collect();
    let mut body = beside_an_address(WINDOWS, letters, &sets, "<x a='&' b='&'>&</x>");
    body.extend([&b"<x>"[..], &[EURO], b"</x>"].concat());
    // As long as 100 000 links may be.
    let own = "l".repeat(298);
    let track = format!(
        "<AdaptationSet mimeType='video/mp4'><Representation id='v'><BaseURL>/{own}/</BaseURL>\
         <SegmentTemplate media='$Number%09d$' duration='1'/></Representation></AdaptationSet>\
         </Period></MPD>"
    );
    body.extend(track.as_bytes());
    body
}

/// Everything that is still there while the links of the track are written
/// out: three timelines beside its own, `encodings` with long names of their
/// own and a long type of their set, and a label that is all that is left of the
/// text. Beside them stand as many elements and attributes as fit.
fn all_that_stays(encodings: usize) -> Vec<u8> {
    let track = |id: &str, count: usize| {
        let runs = "<S d='1' b=''/>".repeat(count);
        format!(
            "<Representation id='{id}'><SegmentTemplate media='$Time$'><SegmentTimeline>{runs}\
             </SegmentTimeline></SegmentTemplate></Representation>"
        )
    };
    let set =
        |inside: &str| format!("<AdaptationSet mimeType='video/mp4'>{inside}</AdaptationSet>");
    let others = ["t0", "t1", "t2"].map(|id| track(id, 98_500)).concat();
    let named = (0..encodings).map(|index| format!("<Representation id='{index:i<505}'/>"));
    let named = format!(
        "<AdaptationSet mimeType='{}/x' lang='{}'><SegmentTemplate media='$Number$' duration='1'/>\
         {}</AdaptationSet>",
        "m".repeat(700),
        "q".repeat(1_000),
        named.collect::<String>()
    );
    let head = format!(
        "{WINDOWS}<MPD mediaPresentationDuration='PT100000S'><Period>{}{named}{}{}\
         <AdaptationSet><Label>",
        set(&others),
        set(&track("v", 99_999)),
        "<x a='' b=''/>".repeat(90_000)
    );
    let tail = b"</Label></AdaptationSet></Period></MPD>";
    let label = [EURO].repeat((LONGEST - head.len() - tail.len()) / 3);
    [head.as_bytes(), &label, tail].concat()
}

/// How a manifest ends that is read, and those that are not.
const READ: Option<&str> = None;
const TOO_LONG: Option<&str> = Some("the playlist is larger than 16777216 bytes");
const TOO_MUCH: Option<&str> = Some("written out");
const TOO_MANY: Option<&str> = Some("more than 10000 periods");

/// Manifests that take more than one limit at a time, or a part of one in a
/// way that is not seen from their length. With each goes what the refusal
/// says, or [`READ`].
fn hostile() -> Vec<(&'static str, usize, Vec<u8>, Option<&'static str>)> {
    let euro = |count: usize| [EURO].repeat(count);
    let value = |bytes: &[u8]| [b"<x a='&", bytes, b"'/>"].concat();
    let part = [euro(2000), b"<!---->".to_vec()].concat();
    let parts = [b"<x>".to_vec(), part.repeat(2_780), b"</x>".to_vec()].concat();
    let elements = |count: usize| "<x a='&' b='&'/>".repeat(count);
    let tracks = |count: usize| {
        let tracks = (0..count).map(|index| {
            format!("<Representation id='r{index}'><BaseURL>v</BaseURL></Representation>")
        });
        format!(
            "<AdaptationSet mimeType='video/mp4'>{}</AdaptationSet>",
            tracks.collect::<String>()
        )
    };
    // Each a list of its own, kept beside the text until all is read.
    let timelines = {
        let runs = "<S d='1' b='&'/>".repeat(99_900);
        let track = |index: usize| {
            format!(
                "<Representation id='t{index}'><SegmentTemplate media='$Time$'>\
                 <SegmentTimeline>{runs}</SegmentTimeline></SegmentTemplate></Representation>"
            )
        };
        let tracks: String = (0..3).map(track).collect();
        format!("<AdaptationSet mimeType='video/mp4'>{tracks}</AdaptationSet>")
    };
    let list = |media: &str| {
        let list = format!("<SegmentURL media='&{media}' mediaRange='1-2'/>").repeat(99_990);
        format!("<SegmentList>{list}</SegmentList>")
    };
    let undeclared = |body: Vec<u8>| {
        let end = body.iter().position(|byte| *byte == b'>').unwrap();
        let mut body = body[end + 1..].to_vec();
        body.iter_mut()
            .filter(|byte| **byte == EURO)
            .for_each(|byte| *byte = 0xff);
        body
    };
    let one_text = |count: usize| [b"<x>".to_vec(), euro(count), b"</x>".to_vec()].concat();
    vec![
        (
            "a text too long once it is read",
            330,
            euros("", &one_text(16_770_000), b" "),
            TOO_LONG,
        ),
        (
            "one long text",
            330,
            euros("", &one_text(5_590_000), b" "),
            READ,
        ),
        (
            "long values",
            300,
            euros("", b"", &value(&euro(21_000))),
            READ,
        ),
        ("a text in parts", 300, euros("", &parts, b" "), READ),
        (
            "values that are no text",
            300,
            undeclared(euros("", b"", &value(&euro(21_000)))),
            READ,
        ),
        (
            "tracks, elements and long values",
            1_600,
            euros(
                &tracks(9_981),
                elements(200_000).as_bytes(),
                &value(&euro(21_000)),
            ),
            TOO_MUCH,
        ),
        (
            "elements and short values",
            330,
            euros("", elements(499_900).as_bytes(), b" "),
            READ,
        ),
        (
            "elements and a long text",
            330,
            euros(&elements(499_900), &one_text(2_700_000), b" "),
            READ,
        ),
        (
            "elements, timelines and a long text",
            330,
            euros(
                &format!("{timelines}{}", elements(200_000)),
                &one_text(2_700_000),
                b" ",
            ),
            READ,
        ),
        (
            "elements, a list and a long text",
            330,
            euros_before(&list(""), &elements(399_900), &one_text(1_900_000), b" "),
            READ,
        ),
        (
            "elements, a list and timelines",
            330,
            euros_before(
                &list(""),
                &format!("{timelines}{}", elements(100_000)),
                b"",
                b" ",
            ),
            READ,
        ),
        (
            "elements and tracks",
            330,
            euros(&tracks(9_981), elements(470_000).as_bytes(), b" "),
            READ,
        ),
        (
            "a list with long names and a long text",
            235,
            euros_before(
                &list(&"s".repeat(98)),
                "",
                &one_text(250_000),
                b"<x a='&' b='&'>&</x>",
            ),
            READ,
        ),
        (
            "a label as long as fits beside elements",
            330,
            euros(
                &format!(
                    "<AdaptationSet><Label>{}</Label></AdaptationSet>",
                    "l".repeat(7_000_000)
                ),
                b"",
                b"<x a='&' b='&'>&</x>",
            ),
            READ,
        ),
        (
            "periods, encodings and a long text",
            330,
            many_periods(WINDOWS, &euro(1_800_000)),
            TOO_LONG,
        ),
        (
            "periods and encodings",
            330,
            many_periods("", b"x"),
            TOO_MANY,
        ),
        ("sets below a long address", 330, many_sets(4_300), TOO_MUCH),
        ("sets below a shorter address", 330, many_sets(2_200), READ),
        (
            "all that stays while links are written out",
            330,
            all_that_stays(7_579),
            READ,
        ),
        (
            "a little more than may stay",
            330,
            all_that_stays(8_500),
            TOO_MUCH,
        ),
    ]
}

/// Serves a manifest at an address of this length, and reads it in a process
/// of its own: once to plan, and once to fetch the track `v`.
async fn plan_and_fetch(name: &str, address: usize, body: Vec<u8>) -> [(String, u64); 2] {
    assert!(body.len() <= LONGEST, "{name}: {}", body.len());
    let server = Server::start(move |request| {
        if request.path().ends_with(".mpd") {
            Reply::ok(body.as_slice())
        } else {
            Reply::status(403)
        }
    })
    .await;
    let around = server.url("/").as_str().len() + "/i.mpd".len();
    let link = server.url(&format!("/{}/i.mpd", "d".repeat(address - around)));
    // The tests here run side by side, and each case has a name of its own.
    let folder = support::folder(&format!("memory-{}", name.replace([' ', ','], "-")));
    let mut measured = Vec::new();
    for (what, folder) in [("plan", None), ("fetch", Some(folder.clone()))] {
        let link = link.clone();
        let one = tokio::task::spawn_blocking(move || measure(&link, folder.as_ref()));
        let (ended, size) = one.await.unwrap();
        println!("{name}: {what} {ended}, {} MB", size / MB);
        assert!(size < MOST, "{name}: a {what} took {size} bytes");
        measured.push((ended, size));
    }
    std::fs::remove_dir_all(&folder).unwrap();
    measured.try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dash_manifest_at_the_default_limits_stays_in_bounds() {
    for (name, address, text) in manifests() {
        let [planned, fetched] = plan_and_fetch(name, address, text.into_bytes()).await;
        // Refused at the first piece, with all of the list made.
        assert_eq!(
            (planned.0.as_str(), fetched.0.as_str()),
            ("planned", "expired"),
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dash_manifest_that_strains_several_limits_stays_in_bounds() {
    for (name, address, body, refusal) in hostile() {
        let [planned, fetched] = plan_and_fetch(name, address, body).await;
        for ((ended, _), end) in [(planned, "planned"), (fetched, "expired")] {
            match refusal {
                None => assert_eq!(ended, end, "{name}"),
                Some(refusal) => assert!(ended.contains(refusal), "{name}: {ended}"),
            }
        }
    }
}

/// 16 MiB of elements with sixteen attributes on each: more than three million
/// attributes, if all of them were kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dash_manifest_full_of_attributes_is_refused_on_the_way() {
    let names = "abcdefghijklmnop".chars();
    let attributes: String = names.map(|name| format!(" {name}=''")).collect();
    let element = format!("<x{attributes}/>");
    let (head, tail) = ("<MPD><Period>", "</Period></MPD>");
    let elements = (LONGEST - head.len() - tail.len()) / element.len();
    let text = format!("{head}{}{tail}", element.repeat(elements));
    assert!(text.len() <= LONGEST && text.len() + element.len() > LONGEST);

    let server = Server::start(move |_| Reply::ok(text.as_str())).await;
    let link = server.url("/i.mpd");
    let folder = support::folder("memory-attributes");
    for (what, folder) in [("plan", None), ("fetch", Some(folder.clone()))] {
        let link = link.clone();
        let measured = tokio::task::spawn_blocking(move || measure(&link, folder.as_ref()));
        let (ended, size) = measured.await.unwrap();
        println!("{elements} elements: {what} {ended}, {} MB", size / MB);
        assert!(
            ended.ends_with("has more than 1000000 attributes"),
            "{ended}"
        );
        assert!(size < MOST, "a {what} took {size} bytes");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}
