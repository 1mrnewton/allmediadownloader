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
/// The bound the README states.
const MOST: u64 = 200 * MB;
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
async fn a_plan_and_a_fetch_at_the_default_limits_stay_below_200_mb() {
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

/// As many bytes as a manifest may have.
const LONGEST: usize = 16 * 1024 * 1024;

/// A manifest in windows-1252 with the track `v`: this in front of the track,
/// and as often as the manifest has room for it. There, a euro sign is one
/// byte, and three in the text made from it.
fn euros(head: &str, inside: &[u8], again: &[u8]) -> Vec<u8> {
    let template = "<SegmentTemplate media='$Number%09d$' duration='1'/>";
    euros_before(template, head, inside, again)
}

/// The same with this description of the segments.
fn euros_before(segments: &str, head: &str, inside: &[u8], again: &[u8]) -> Vec<u8> {
    let head = format!(
        "<?xml version='1.0' encoding='windows-1252'?><MPD mediaPresentationDuration='PT100000S'>\
         <Period>{head}"
    );
    let tail = format!(
        "<AdaptationSet mimeType='video/mp4'><Representation id='v'>{segments}\
         </Representation></AdaptationSet></Period></MPD>"
    );
    let mut body = [head.as_bytes(), inside].concat();
    let left = LONGEST - body.len() - tail.len();
    body.extend(again.repeat(left / again.len()));
    body.extend(tail.as_bytes());
    body
}

/// Manifests that take more than one limit at a time, or a part of one in a
/// way that is not seen from their length. Those that end as `true` says are
/// read, and the others are refused.
fn hostile() -> Vec<(&'static str, usize, Vec<u8>, bool)> {
    let euro = |count: usize| [0x80].repeat(count);
    let value = |bytes: &[u8]| [b"<x a='&", bytes, b"'/>"].concat();
    let part = [euro(2000), b"<!---->".to_vec()].concat();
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
    let list = "<SegmentURL media='&' mediaRange='1-2'/>".repeat(99_990);
    let list = format!("<SegmentList>{list}</SegmentList>");
    let undeclared = |body: Vec<u8>| {
        let end = body.iter().position(|byte| *byte == b'>').unwrap();
        let mut body = body[end + 1..].to_vec();
        body.iter_mut()
            .filter(|byte| **byte == 0x80)
            .for_each(|byte| *byte = 0xff);
        body
    };
    let one_text = |count: usize| [b"<x>".to_vec(), euro(count), b"</x>".to_vec()].concat();
    vec![
        (
            "one long text",
            330,
            euros("", &one_text(16_770_000), b" "),
            true,
        ),
        (
            "long values",
            300,
            euros("", b"", &value(&euro(21_000))),
            false,
        ),
        ("a text in parts", 300, euros("<x>", b"", &part), false),
        (
            "values that are no text",
            300,
            undeclared(euros("", b"", &value(&euro(21_000)))),
            false,
        ),
        (
            "tracks, elements and long values",
            1_600,
            euros(
                &tracks(9_981),
                elements(200_000).as_bytes(),
                &value(&euro(21_000)),
            ),
            false,
        ),
        (
            "elements and short values",
            330,
            euros("", elements(499_900).as_bytes(), b" "),
            true,
        ),
        (
            "elements and a long text",
            330,
            euros(&elements(499_900), &one_text(8_300_000), b" "),
            true,
        ),
        (
            "elements, timelines and a long text",
            330,
            euros(
                &format!("{timelines}{}", elements(200_000)),
                &one_text(8_000_000),
                b" ",
            ),
            true,
        ),
        (
            "elements, a list and a long text",
            330,
            euros_before(
                &list,
                &elements(399_900),
                &one_text(16_600_000 - 399_900 * 17 - list.len()),
                b" ",
            ),
            true,
        ),
        (
            "elements, a list and timelines",
            330,
            euros_before(
                &list,
                &format!("{timelines}{}", elements(100_000)),
                b"",
                b" ",
            ),
            true,
        ),
        (
            "elements and tracks",
            330,
            euros(&tracks(9_981), elements(470_000).as_bytes(), b" "),
            true,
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
    for (name, address, body, is_read) in hostile() {
        let [planned, fetched] = plan_and_fetch(name, address, body).await;
        for ((ended, _), end) in [(planned, "planned"), (fetched, "expired")] {
            if is_read {
                assert_eq!(ended, end, "{name}");
            } else {
                assert!(ended.contains("written out"), "{name}: {ended}");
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
