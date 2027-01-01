//! The limits that keep a hostile or broken manifest small.

#![allow(clippy::unwrap_used)]

use std::{
    panic::resume_unwind,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use allmedia_dash::{
    AdaptationSet, DashError, Limits, Manifest, Representation, Url, parse, parse_with,
};

fn address() -> Url {
    Url::parse("https://media.example/a/m.mpd").unwrap()
}

/// A manifest of ten thousand million seconds with this description.
fn long(description: &str) -> String {
    format!(
        "<MPD mediaPresentationDuration='PT10000000000S'><Period><AdaptationSet>{description}\
         <Representation id='v'/></AdaptationSet></Period></MPD>"
    )
}

fn timeline(entries: &str) -> String {
    format!(
        "<SegmentTemplate timescale='100' media='$Time$'><SegmentTimeline>{entries}\
         </SegmentTimeline></SegmentTemplate>"
    )
}

fn count(manifest: &Manifest) -> usize {
    let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
    encoding.segments().unwrap().len()
}

/// For what must not do as much work as a text asks for: that would take hours.
/// So the work has a thread of its own, and a minute only ends a hang.
fn in_no_time<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    let thread = thread::spawn(move || done.send(work()).is_ok());
    match result.recv_timeout(Duration::from_secs(60)) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => panic!("not done after 60 s: it hangs"),
        // It ended without a result.
        Err(RecvTimeoutError::Disconnected) => match thread.join() {
            Err(panic) => resume_unwind(panic),
            Ok(_) => unreachable!("it sent something"),
        },
    }
}

#[test]
fn the_defaults() {
    let limits = Limits::default();
    assert_eq!(limits.max_segments, 100_000);
    assert_eq!(limits.max_entries, 10_000);
    assert_eq!(limits.max_elements, 500_000);
    assert_eq!(limits.max_attributes, 1_000_000);
    assert_eq!(limits.max_depth, 64);
    assert_eq!(limits.max_attribute_bytes, 65_536);
    assert_eq!(limits.max_resolved_bytes, 67_108_864);
    assert_eq!(Limits::MAX_ATTRIBUTES, 128);
    assert_eq!(Limits::MAX_NAME_BYTES, 255);
    assert_eq!(Limits::MAX_LINK_BYTES, 8192);
}

#[test]
fn a_million_million_segments_from_one_attribute() {
    let refused = Err(DashError::TooManySegments { limit: 100_000 });
    for description in [
        // 10^10 seconds in hundredths.
        "<SegmentTemplate timescale='100' duration='1' media='$Number$'/>".to_owned(),
        "<SegmentTemplate media='$Number$' endNumber='1000000000000'/>".to_owned(),
        timeline("<S d='1' r='999999999999'/>"),
        timeline("<S d='1' r='18446744073709551615'/>"),
        timeline("<S d='1' r='-1'/>"),
        timeline("<S t='0' d='1' r='-1'/><S t='1000000000000' d='1'/>"),
    ] {
        let text = long(&description);
        assert_eq!(
            in_no_time(move || parse(&text, &address())),
            refused,
            "{description}"
        );
    }
}

#[test]
fn a_limit_as_high_as_it_goes_still_builds_nothing() {
    // What is counted is not made: the list of a million million segments
    // takes no more room than that of one.
    let limits = Limits {
        max_segments: usize::MAX,
        ..Limits::default()
    };
    let text = long("<SegmentTemplate timescale='100' duration='1' media='$Number$'/>");
    let (segments, first) = in_no_time(move || {
        let manifest = parse_with(&text, &address(), &limits).unwrap();
        let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
        let first = encoding.segments().unwrap().next().unwrap().unwrap();
        (count(&manifest), first.url)
    });
    assert_eq!(segments, 1_000_000_000_000);
    assert_eq!(first.as_str(), "https://media.example/a/1");
}

#[test]
fn the_segment_limit_is_exact_and_the_callers_to_set() {
    let limits = Limits {
        max_segments: 4,
        ..Limits::default()
    };
    let read = |description: &str| {
        let text = format!(
            "<MPD mediaPresentationDuration='PT10S'><Period><AdaptationSet>{description}\
             <Representation id='v'/></AdaptationSet></Period></MPD>"
        );
        parse_with(&text, &address(), &limits).map(|manifest| count(&manifest))
    };
    let refused = Err(DashError::TooManySegments { limit: 4 });
    let list = |entries: usize| {
        let entries = "<SegmentURL media='a'/>".repeat(entries);
        format!("<SegmentList>{entries}</SegmentList>")
    };
    assert_eq!(read(&list(4)), Ok(4));
    assert_eq!(read(&list(5)), refused);
    let by_time = |r: usize| timeline(&format!("<S d='1' r='{r}'/>"));
    assert_eq!(read(&by_time(3)), Ok(4));
    assert_eq!(read(&by_time(4)), refused);
    let by_number = |timescale: usize| {
        format!("<SegmentTemplate timescale='{timescale}' duration='10' media='$Number$'/>")
    };
    assert_eq!(read(&by_number(4)), Ok(4));
    assert_eq!(read(&by_number(5)), refused);
}

#[test]
fn periods_sets_and_encodings_are_counted_together() {
    let text = |sets: usize, encodings: usize| {
        let set = format!(
            "<AdaptationSet>{}</AdaptationSet>",
            "<Representation/>".repeat(encodings)
        );
        format!(
            "<MPD><BaseURL>v</BaseURL><Period>{}</Period></MPD>",
            set.repeat(sets)
        )
    };
    let limits = Limits {
        max_entries: 7,
        ..Limits::default()
    };
    assert!(parse_with(&text(2, 2), &address(), &limits).is_ok());
    let refused = Err(DashError::TooManyEntries { limit: 7 });
    assert_eq!(parse_with(&text(2, 3), &address(), &limits), refused);
    assert_eq!(parse_with(&text(7, 0), &address(), &limits), refused);
    let periods = format!("<MPD>{}</MPD>", "<Period/>".repeat(8));
    assert_eq!(parse_with(&periods, &address(), &limits), refused);
    // Before any more of them are looked at, or listed.
    let linked = format!(
        "<MPD>{}<Period xlink:href='x'/></MPD>",
        "<Period/>".repeat(8)
    );
    assert_eq!(parse_with(&linked, &address(), &limits), refused);

    assert!(parse(&text(1, 9_998), &address()).is_ok());
    assert_eq!(
        parse(&text(1, 9_999), &address()),
        Err(DashError::TooManyEntries { limit: 10_000 })
    );
}

#[test]
fn links_are_measured_after_they_are_resolved() {
    let too_long = DashError::LinkTooLong { line: 2 };
    let described = |description: &str| {
        format!(
            "<MPD mediaPresentationDuration='PT40S'><Period><AdaptationSet><Representation>\n\
             {description}</Representation></AdaptationSet></Period></MPD>"
        )
    };
    let read = |description: &str| {
        let manifest = parse(&described(description), &address())?;
        let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
        let segments = encoding.segments()?;
        segments.collect::<Result<Vec<_>, _>>()
    };
    let half = "x".repeat(Limits::MAX_LINK_BYTES / 2);
    let folder = format!("<BaseURL>{half}/</BaseURL>");
    // Four bytes that become twelve in a link.
    let wide = "\u{1f600}".repeat(1000);
    for link in [half.as_str(), wide.as_str()] {
        for outer in ["", folder.as_str()] {
            let expected = outer.is_empty() && link == half;
            for description in [
                format!("{outer}<SegmentTemplate media='{link}$Number$' duration='4'/>"),
                format!("{outer}<SegmentList><SegmentURL media='{link}'/></SegmentList>"),
            ] {
                match read(&description) {
                    Ok(_) => assert!(expected),
                    Err(error) => assert!(!expected && error == too_long, "{error}"),
                }
            }
        }
    }

    // The limit is exact.
    let room = Limits::MAX_LINK_BYTES - "https://media.example/a/".len();
    let numbered = |length: usize| {
        let name = "x".repeat(length);
        format!("<SegmentTemplate media='{name}$Number$' duration='4'/>")
    };
    // Ten segments, and the last has a number of two digits.
    assert_eq!(read(&numbered(room - 2)).unwrap().len(), 10);
    let manifest = parse(&described(&numbered(room - 1)), &address()).unwrap();
    let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
    let segments: Vec<_> = encoding.segments().unwrap().collect();
    assert!(segments[..9].iter().all(Result::is_ok));
    assert_eq!(segments[9..], [Err(too_long.clone())]);
    let list = |length: usize| {
        let name = "x".repeat(length);
        format!("<SegmentList><SegmentURL media='{name}'/></SegmentList>")
    };
    let longest = read(&list(room)).unwrap().remove(0);
    assert_eq!(longest.url.as_str().len(), Limits::MAX_LINK_BYTES);
    assert_eq!(read(&list(room + 1)), Err(too_long));
}

#[test]
fn a_doctype_with_nested_entities_is_refused() {
    let mut text = String::from("<?xml version='1.0'?>\n<!DOCTYPE MPD [\n<!ENTITY a0 'ha'>\n");
    for level in 1..60 {
        let inner = format!("&a{};", level - 1).repeat(10);
        text.push_str(&format!("<!ENTITY a{level} '{inner}'>\n"));
    }
    text.push_str("]>\n<MPD><Period id='&a59;'/></MPD>");
    assert_eq!(
        in_no_time(move || parse(&text, &address())),
        Err(DashError::Doctype { line: 2 })
    );
}

#[test]
fn elements_nested_very_deep() {
    let deep = |depth: usize, name: &str| {
        format!(
            "<MPD><Period>{}{}</Period></MPD>",
            format!("<{name}>").repeat(depth),
            format!("</{name}>").repeat(depth)
        )
    };
    for name in ["a", "Period", "AdaptationSet"] {
        let text = deep(100_000, name);
        // The depth itself is harmless: nothing here calls itself.
        let limits = Limits {
            max_depth: usize::MAX,
            ..Limits::default()
        };
        assert!(parse_with(&text, &address(), &limits).is_ok());
        assert_eq!(
            in_no_time(move || parse(&text, &address())),
            Err(DashError::TooDeep { limit: 64 })
        );
    }
    let unclosed = "<MPD>".repeat(100_000);
    assert_eq!(
        parse(&unclosed, &address()),
        Err(DashError::TooDeep { limit: 64 })
    );
}

#[test]
fn elements_and_attributes() {
    let text = format!("<MPD><Period>{}</Period></MPD>", "<S/>".repeat(499_999));
    assert_eq!(
        parse(&text, &address()),
        Err(DashError::TooManyElements { limit: 500_000 })
    );
    // Few enough elements, with sixteen attributes on each.
    let names = "abcdefghijklmnop".chars();
    let sixteen: String = names.map(|name| format!(" {name}=''")).collect();
    let many = |elements: usize| {
        let elements = format!("<x{sixteen}/>").repeat(elements);
        format!("<MPD><BaseURL>v</BaseURL><Period>{elements}</Period></MPD>")
    };
    assert!(parse(&many(62_500), &address()).is_ok());
    let error = parse(&many(62_501), &address()).unwrap_err();
    assert_eq!(error, DashError::TooManyAttributes { limit: 1_000_000 });
    assert_eq!(
        error.to_string(),
        "the manifest has more than 1000000 attributes"
    );
    let text = format!("<MPD><Period id='{}'/></MPD>", "x".repeat(65_537));
    assert_eq!(
        parse(&text, &address()),
        Err(DashError::AttributesTooLarge { line: 1 })
    );
}

/// What a set says is looked up again for each encoding in it. So nothing there
/// may be long beside the value itself: these are refused where they stand,
/// before there is an encoding to look anything up for.
#[test]
fn a_set_with_a_long_attribute_and_many_encodings() {
    const LONG: usize = 12_000_000;
    let read = |attribute: &str| {
        let encodings = "<Representation id='v'/>".repeat(9_990);
        let text = format!(
            "<MPD mediaPresentationDuration='PT8S'><Period>\n<AdaptationSet {attribute}>\
             <SegmentTemplate media='$Number$' duration='4'/>{encodings}</AdaptationSet>\
             </Period></MPD>"
        );
        parse(&text, &address()).map(|manifest| {
            let sets = &manifest.periods[0].adaptation_sets;
            sets[0].representations.len()
        })
    };
    let refused = |what| Err(DashError::NameTooLong { line: 2, what });
    let spaces = " ".repeat(LONG);
    for attribute in [
        format!("mimeType{spaces}='video/mp4'"),
        format!("mimeType={spaces}'video/mp4'"),
    ] {
        let space = refused("the space around the = of an attribute");
        assert_eq!(read(&attribute), space);
    }
    let name = format!("{}='1'", "a".repeat(LONG));
    assert_eq!(read(&name), refused("the name of an attribute"));
    // As many encodings are fine when the attribute is.
    assert_eq!(read("mimeType = 'video/mp4'"), Ok(9_990));
}

/// A day in segments of two seconds, with one timeline for each of `sets`
/// adaptation sets. No two entries are run together, so every segment has its
/// own.
fn a_day(sets: usize, entry: impl Fn(usize) -> String) -> String {
    const SEGMENTS: usize = 24 * 3600 / 2;
    let entries: String = (0..SEGMENTS).map(entry).collect();
    let set = format!(
        "<AdaptationSet mimeType='video/mp4'>{}<Representation id='v'/></AdaptationSet>",
        format_args!(
            "<SegmentTemplate timescale='90000' media='$Time$.m4s'><SegmentTimeline>{entries}\
             </SegmentTimeline></SegmentTemplate>"
        )
    );
    format!(
        "<MPD mediaPresentationDuration='PT24H'><Period>{}</Period></MPD>",
        set.repeat(sets)
    )
}

#[test]
fn a_day_in_two_second_segments_is_far_below_the_limits() {
    let with_time = |index: usize| format!("<S t=\"{}\" d=\"180000\"/>\n", index * 180_000);
    let with_count = |index: usize| {
        let time = index * 180_000;
        format!("<S t=\"{time}\" d=\"180000\" r=\"0\"/>\n")
    };
    let segments = |text: &str| {
        let manifest = parse(text, &address())?;
        let sets = &manifest.periods[0].adaptation_sets;
        let counts = sets.iter().map(|set| set.representations[0].segments());
        counts
            .map(|segments| segments.map(|segments| segments.len()))
            .collect::<Result<Vec<_>, _>>()
    };
    // Pictures, sound and a second language: 129 603 of 500 000 elements and
    // so on, 259 000 or 389 000 of 1 000 000 attributes.
    let three = a_day(3, with_time);
    assert_eq!(segments(&three), Ok(vec![43_200; 3]));
    assert_eq!(segments(&a_day(3, with_count)), Ok(vec![43_200; 3]));
    let tight = Limits {
        max_elements: 130_000,
        max_attributes: 260_000,
        ..Limits::default()
    };
    assert!(parse_with(&three, &address(), &tight).is_ok());

    // As many as fit, below the 16 MiB a caller usually reads.
    let (seven, eleven) = (a_day(7, with_count), a_day(11, with_time));
    assert!(seven.len().max(eleven.len()) < 16 * 1024 * 1024);
    assert_eq!(segments(&seven), Ok(vec![43_200; 7]));
    assert_eq!(segments(&eleven), Ok(vec![43_200; 11]));
    assert_eq!(
        segments(&a_day(8, with_count)),
        Err(DashError::TooManyAttributes { limit: 1_000_000 })
    );
    assert_eq!(
        segments(&a_day(12, with_time)),
        Err(DashError::TooManyElements { limit: 500_000 })
    );
}

/// A long text on the set, and as many encodings as may be: each keeps its
/// own copy of what it describes itself with, so that must be short.
#[test]
fn what_every_encoding_repeats_is_dropped_when_it_is_long() {
    let read = |set: &str| {
        let text = format!(
            "<MPD><Period><AdaptationSet {set}><Representation><BaseURL>v</BaseURL>\
             </Representation></AdaptationSet></Period></MPD>"
        );
        let mut manifest = parse(&text, &address()).unwrap();
        let mut set = manifest.periods.remove(0).adaptation_sets.remove(0);
        set.representations.remove(0)
    };
    let codecs = |count: usize| read(&format!("codecs='{}'", vec!["a"; count].join(","))).codecs;
    assert_eq!(codecs(16).len(), 16);
    assert_eq!(codecs(17), Vec::<String>::new());
    // Empty entries are none.
    assert_eq!(read("codecs=',,,,,,,,,,,,,,,,,,,,vp9,'").codecs, ["vp9"]);

    // A number is read again for every encoding, zeros in front included.
    let width = |digits: usize| read(&format!("width='{:0>digits$}'", 7)).width;
    assert_eq!((width(1024), width(1025)), (Some(7), None));

    let long = "x".repeat(1025);
    for set in [
        format!("contentType='{long}'"),
        format!("mimeType='{long}/{long}'"),
        format!("mimeType='application/{long}'"),
    ] {
        let encoding = read(&set);
        assert_eq!((encoding.content_type, encoding.mime_type), (None, None));
    }
}

#[test]
fn the_links_of_all_encodings_together() {
    let text = |set: &str, encoding: &str, count: usize| {
        format!(
            "<MPD mediaPresentationDuration='PT8S'><Period><AdaptationSet>{set}{}\
             </AdaptationSet></Period></MPD>",
            format!("<Representation id='v'>{encoding}</Representation>").repeat(count)
        )
    };
    let long = "x".repeat(8_000);
    let refused = Err(DashError::LinksTooLarge { limit: 67_108_864 });
    let folder = format!("<BaseURL>{long}/</BaseURL>");
    for (set, encoding) in [
        // An address above, and a short one of its own in each.
        (folder.as_str(), "<BaseURL>v</BaseURL>"),
        (
            &format!("<SegmentTemplate duration='4' media='{long}$Number$'/>"),
            "",
        ),
        // No long text, but many parts to keep apart.
        (
            &format!(
                "<SegmentTemplate duration='4' media='{}'/>",
                "$Number$a".repeat(350)
            ),
            "",
        ),
        (
            &format!("<SegmentTemplate duration='4' media='$Number$' initialization='{long}'/>"),
            "",
        ),
        (
            &format!(
                "{folder}<SegmentList><Initialization sourceURL='i'/><SegmentURL media='a'/>\
                 </SegmentList>"
            ),
            "",
        ),
    ] {
        let many = text(set, encoding, 9_900);
        assert_eq!(parse(&many, &address()), refused);
        assert!(parse(&text(set, encoding, 1_000), &address()).is_ok());
    }

    // An address that all share is there once.
    let shared = format!("{folder}<SegmentTemplate duration='4' media='$Number$'/>");
    assert!(parse(&text(&shared, "", 9_900), &address()).is_ok());
}

/// The smallest `max_resolved_bytes` that lets a manifest through, without
/// what its text takes.
fn kept(text: &str) -> usize {
    let fits = |max_resolved_bytes: usize| {
        let limits = Limits {
            max_resolved_bytes: max_resolved_bytes as u64,
            ..Limits::default()
        };
        match parse_with(text, &address(), &limits) {
            Ok(_) => true,
            Err(DashError::LinksTooLarge { limit }) => {
                assert_eq!(limit, limits.max_resolved_bytes);
                false
            }
            Err(error) => panic!("{error}"),
        }
    };
    let (mut refused, mut enough) = (text.len() - 1, 1 << 26);
    assert!(!fits(refused) && fits(enough));
    while enough - refused > 1 {
        let middle = refused.midpoint(enough);
        if fits(middle) {
            enough = middle;
        } else {
            refused = middle;
        }
    }
    enough - text.len()
}

/// Whatever is copied out of the text or made from it counts, at no less than
/// it takes on a 64-bit machine.
#[test]
fn everything_that_is_kept_beside_the_text_counts() {
    let text = |set: &str, encoding: &str| {
        format!(
            "<MPD mediaPresentationDuration='PT8S'><Period><AdaptationSet {set}\
             <Representation {encoding}</Representation></AdaptationSet></Period></MPD>"
        )
    };
    let (set, encoding) = ("><BaseURL>v</BaseURL>", ">");
    let nothing = kept(&text(set, encoding));
    let long = "x".repeat(1_000);
    let many = |one: &str| one.repeat(100);
    let list = |inside: &str| format!("{set}<SegmentList>{}</SegmentList>", many(inside));
    let runs = format!(
        "{set}<SegmentTemplate media='$Time$'><SegmentTimeline>{}</SegmentTimeline>\
         </SegmentTemplate>",
        many("<S d='1'/>")
    );
    let string = size_of::<String>();
    for (what, set, encoding, least) in [
        (
            "a value with entities",
            &*format!("{set}<x a='&{long}'/>"),
            encoding,
            1_000,
        ),
        (
            "a text with entities",
            &*format!("{set}<x>&{long}</x>"),
            encoding,
            1_000,
        ),
        (
            "a text in parts",
            &*format!("{set}<x>{long}<!---->b</x>"),
            encoding,
            1_001,
        ),
        (
            "an address",
            &*format!("><BaseURL>{long}</BaseURL>"),
            encoding,
            2_000,
        ),
        (
            "a list",
            &*list("<SegmentURL media='abcd'/>"),
            encoding,
            100 * (48 + 4),
        ),
        ("a timeline", &*runs, encoding, 100 * 48),
        (
            "roles",
            &*format!(
                "{set}{}",
                many("<Role schemeIdUri='urn:mpeg:dash:role:2011' value='a'/>")
            ),
            encoding,
            100 * (string + 1),
        ),
        (
            "a label",
            &*format!("{set}<Label>{long}</Label>"),
            encoding,
            1_000,
        ),
        (
            "a language",
            &*format!("lang='{long}'{set}"),
            encoding,
            1_000,
        ),
        (
            "a kind",
            &*format!("contentType='{long}'{set}"),
            encoding,
            2_000,
        ),
        (
            "a scheme",
            &*format!(
                "{set}<ContentProtection schemeIdUri='{}'/>",
                "x".repeat(256)
            ),
            encoding,
            2 * 256,
        ),
        ("an id", set, &*format!("id='{long}'>"), 1_000),
        ("codecs", set, &*format!("codecs='{long}'>"), 1_000),
        (
            "encodings it depends on",
            set,
            &*format!("dependencyId='{}'>", many("a ")),
            100 * (string + 1),
        ),
    ] {
        let more = kept(&text(set, encoding)) - nothing;
        assert!(more >= least, "{what}: {more} of {least}");
        // Erring upwards has an end, too.
        assert!(more <= 5 * least, "{what}: {more} for {least}");
    }
}

/// A text has a piece of memory of its own, of 16 bytes at least, and a list
/// has room for four with its first entry.
#[test]
fn what_is_small_counts_with_the_room_it_gets() {
    let sets = |count: usize, codecs: &str| {
        let set =
            format!("<AdaptationSet><Representation id='v' codecs='{codecs}'/></AdaptationSet>");
        let sets = set.repeat(count);
        kept(&format!(
            "<MPD><BaseURL>v</BaseURL><Period>{sets}</Period></MPD>"
        ))
    };
    const MORE: usize = 256;
    let each = (sets(2 * MORE, "") - sets(MORE, "")) / MORE;
    let least = size_of::<AdaptationSet>() + 4 * size_of::<Representation>() + 16 + 1;
    assert!((least..2 * least).contains(&each), "{each} of {least}");

    let codecs = (sets(MORE, &["a"; 16].join(",")) - sets(MORE, "")) / MORE;
    let least = 16 * (size_of::<String>() + 16 + 1);
    assert!((least..2 * least).contains(&codecs), "{codecs} of {least}");
}

/// Text that is short as it is sent, and long as it is read: a server names
/// an encoding in which a sign of three bytes is one.
#[test]
fn long_text_and_what_is_copied_of_it_count_together() {
    let refused = Err(DashError::LinksTooLarge { limit: 67_108_864 });
    let manifest =
        |inside: &str| format!("<MPD><BaseURL>v</BaseURL><Period>{inside}</Period></MPD>");
    let euros = "\u{20ac}".repeat(21_000);
    let inside = |one: &str, bytes: usize| manifest(&one.repeat(bytes / one.len()));
    // 48 MiB as they stand are read, and refused when they have to be copied.
    let value = format!("<x a='{euros}'/>");
    assert!(parse(&inside(&value, 48 << 20), &address()).is_ok());
    assert_eq!(parse(&inside(&value, 65 << 20), &address()), refused);
    let copied = format!("<x a='&{euros}'/>");
    assert_eq!(parse(&inside(&copied, 48 << 20), &address()), refused);
    let part = format!("{euros}<!---->");
    let parts = format!("<x>{}</x>", part.repeat((48 << 20) / part.len()));
    assert_eq!(parse(&manifest(&parts), &address()), refused);
}
