//! Everything the parser refuses, each with the line it points at.

#![allow(clippy::unwrap_used)]

use allmedia_dash::{DashError, Limits, Url, parse};

fn refused(text: &str) -> DashError {
    match parse(text, &Url::parse("https://media.example/a/m.mpd").unwrap()) {
        Err(error) => {
            assert!(!error.to_string().is_empty());
            error
        }
        Ok(manifest) => panic!("expected a refusal of {text}, got {manifest:?}"),
    }
}

fn accepted(text: &str) {
    parse(text, &Url::parse("https://media.example/a/m.mpd").unwrap()).unwrap();
}

/// Puts a segment description on line 2, in an encoding with an id and a
/// bandwidth.
fn described(description: &str) -> String {
    format!(
        "<MPD mediaPresentationDuration='PT10S'><Period><AdaptationSet><Representation id='v' bandwidth='1'>\n\
         {description}</Representation></AdaptationSet></Period></MPD>"
    )
}

/// The reason why a description is refused; the element and the line must be
/// these.
fn reason(element: &str, line: usize, description: &str) -> &'static str {
    match refused(&described(description)) {
        DashError::InvalidElement {
            line: at,
            element: name,
            reason,
        } => {
            assert_eq!((name, at), (element, line), "{description}: {reason}");
            reason
        }
        other => panic!("{description}: {other:?}"),
    }
}

#[test]
fn texts_that_are_no_manifest() {
    for text in [
        "",
        "#EXTM3U\n",
        "{\"error\":\"gone\"}",
        "<html><body>403</body></html>",
        "<SmoothStreamingMedia/>",
        "<mpd><Period/></mpd>",
    ] {
        assert_eq!(refused(text), DashError::NotAManifest, "{text:?}");
    }
    assert_eq!(
        refused("<!doctype html><html>"),
        DashError::Doctype { line: 1 }
    );
    assert_eq!(refused("<MPD/>"), DashError::Empty);
    assert_eq!(refused("<MPD><AdaptationSet/></MPD>"), DashError::Empty);
}

#[test]
fn broken_xml() {
    assert!(matches!(
        refused("<MPD>\n<Period>\n"),
        DashError::InvalidXml { line: 3, .. }
    ));
}

#[test]
fn elements_in_other_documents() {
    let link = "xlink:href='https://ads.example/1' xlink:actuate='onLoad'";
    let linked = |line, element| DashError::XlinkNotSupported { line, element };
    assert_eq!(
        refused(&format!("<MPD><Period/>\n<Period {link}/></MPD>")),
        linked(2, "Period")
    );
    assert_eq!(
        refused(&format!(
            "<MPD><Period>\n<AdaptationSet {link}/></Period></MPD>"
        )),
        linked(2, "AdaptationSet")
    );
    assert_eq!(
        refused(&described(&format!("<SegmentList {link}/>"))),
        linked(2, "SegmentList")
    );
    assert_eq!(
        refused(&described(&format!(
            "<SegmentTemplate media='$Number$'>\n<SegmentTimeline {link}/></SegmentTemplate>"
        ))),
        linked(3, "SegmentTimeline")
    );
    // Whatever the prefix is called.
    assert_eq!(
        refused("<MPD><Period x:href='https://ads.example/1'/></MPD>"),
        linked(1, "Period")
    );
    // An event stream is not part of the media.
    accepted(&format!(
        "<MPD><Period><EventStream {link}/></Period></MPD>"
    ));
}

#[test]
fn times_the_segment_count_depends_on() {
    for text in [
        "<MPD mediaPresentationDuration='10'><Period/></MPD>",
        "<MPD mediaPresentationDuration='P1Y'><Period/></MPD>",
        "<MPD><Period start='soon'/></MPD>",
        "<MPD><Period duration='-PT1S'/></MPD>",
    ] {
        assert!(
            matches!(refused(text), DashError::InvalidElement { line: 1, .. }),
            "{text}"
        );
    }
    // Nothing is counted from these.
    accepted("<MPD minimumUpdatePeriod='x' timeShiftBufferDepth='y'><Period/></MPD>");
}

#[test]
fn an_encoding_that_is_nowhere() {
    let nowhere = "no BaseURL and no segments say where the media is";
    let text =
        "<MPD><Period><AdaptationSet>\n<Representation id='v'/></AdaptationSet></Period></MPD>";
    assert_eq!(
        refused(text),
        DashError::InvalidElement {
            line: 2,
            element: "Representation",
            reason: nowhere
        }
    );
    assert_eq!(
        reason("Representation", 1, "<SegmentBase indexRange='0-9'/>"),
        nowhere
    );
    assert_eq!(
        reason(
            "SegmentURL",
            2,
            "<SegmentList><SegmentURL mediaRange='0-9'/></SegmentList>"
        ),
        nowhere
    );
    assert_eq!(
        reason(
            "Initialization",
            2,
            "<SegmentList><Initialization range='0-9'/><SegmentURL media='a'/></SegmentList>"
        ),
        nowhere
    );
}

/// The ways to say that a file is where the `BaseURL` is.
const ON_THE_BASE: [(&str, &str); 4] = [
    ("Representation", ""),
    ("Representation", "<SegmentBase indexRange='0-9'/>"),
    (
        "SegmentURL",
        "<SegmentList><SegmentURL mediaRange='0-9'/><SegmentURL mediaRange='10-19'/></SegmentList>",
    ),
    (
        "Initialization",
        "<SegmentList><Initialization range='0-9'/><SegmentURL media='a'/></SegmentList>",
    ),
];

/// The reason why an encoding described by `inner` is refused when `outer`
/// stands at the top of the manifest.
fn reason_below(outer: &str, element: &str, inner: &str) -> &'static str {
    let text = format!(
        "<MPD mediaPresentationDuration='PT10S'>{outer}<Period><AdaptationSet>\
         <Representation id='v'>{inner}</Representation></AdaptationSet></Period></MPD>"
    );
    match refused(&text) {
        DashError::InvalidElement {
            element: name,
            reason,
            ..
        } if name == element => reason,
        other => panic!("{text}: {other:?}"),
    }
}

#[test]
fn an_empty_base_url_is_no_place_either() {
    for empty in [
        "<BaseURL/>",
        "<BaseURL></BaseURL>",
        "<BaseURL> \n </BaseURL>",
        "<BaseURL><!-- none --></BaseURL>",
        "<BaseURL/><BaseURL></BaseURL>",
    ] {
        for (element, segments) in ON_THE_BASE {
            let nowhere = "no BaseURL and no segments say where the media is";
            assert_eq!(reason_below(empty, element, segments), nowhere, "{empty}");
            let inner = format!("{empty}{segments}");
            assert_eq!(reason_below("", element, &inner), nowhere, "{empty}");
        }
    }
}

#[test]
fn a_base_url_that_leads_back_to_the_manifest() {
    // The manifest is https://media.example/a/m.mpd.
    for link in [
        "?a=1",
        "#t",
        "m.mpd",
        "../a/m.mpd?token=t#x",
        "https://media.example/a/m.mpd",
        "&#1;",
    ] {
        let link = format!("<BaseURL>{link}</BaseURL>");
        for (element, segments) in ON_THE_BASE {
            let itself = "BaseURL leads back to the manifest itself";
            assert_eq!(reason_below(&link, element, segments), itself, "{link}");
            let inner = format!("{link}{segments}");
            assert_eq!(reason_below("", element, &inner), itself, "{link}");
        }
    }
    // As the place other links start from it is as good as any.
    accepted(&described(
        "<BaseURL>m.mpd</BaseURL><SegmentTemplate media='$Number$' duration='4'/>",
    ));
}

#[test]
fn numbers_of_a_segment_description() {
    for (attribute, expected) in [
        ("timescale='0'", "timescale is 0"),
        ("timescale='1.5'", "timescale is not a whole number"),
        ("timescale='-1'", "timescale is not a whole number"),
        (
            "timescale='18446744073709551616'",
            "timescale is not a whole number",
        ),
        ("duration='0'", "duration is 0"),
        ("duration='x'", "duration is not a whole number"),
        ("startNumber='-1'", "startNumber is not a whole number"),
        ("endNumber='+1'", "endNumber is not a whole number"),
        (
            "presentationTimeOffset='1e3'",
            "presentationTimeOffset is not a whole number",
        ),
    ] {
        for element in ["SegmentBase", "SegmentList", "SegmentTemplate"] {
            assert_eq!(
                reason(element, 2, &format!("<{element} media='a' {attribute}/>")),
                expected
            );
        }
    }
}

#[test]
fn two_descriptions_in_one_place() {
    let expected = "a second description of the segments in one place";
    assert_eq!(
        reason(
            "SegmentList",
            3,
            "<SegmentTemplate media='a'/>\n<SegmentList/>"
        ),
        expected
    );
    assert_eq!(
        reason(
            "SegmentTemplate",
            2,
            "<SegmentTemplate media='a'/><SegmentTemplate media='b'/>"
        ),
        expected
    );
}

#[test]
fn byte_ranges() {
    let expected = "the byte range is not first-last";
    for range in ["9-0", "5-", "-5", "x", "0-18446744073709551615"] {
        assert_eq!(
            reason(
                "SegmentURL",
                3,
                &format!(
                    "<SegmentList>\n<SegmentURL media='a' mediaRange='{range}'/></SegmentList>"
                )
            ),
            expected
        );
        assert_eq!(
            reason(
                "Initialization",
                3,
                &format!(
                    "<BaseURL>a</BaseURL><SegmentBase>\n<Initialization range='{range}'/></SegmentBase>"
                )
            ),
            expected
        );
    }
}

#[test]
fn a_list_entry_that_says_nothing() {
    let text =
        "<BaseURL>a</BaseURL><SegmentList><SegmentURL media='a'/>\n<SegmentURL/></SegmentList>";
    assert_eq!(
        reason("SegmentURL", 3, text),
        "neither media nor mediaRange says which segment it is"
    );
    // Alone it can only be the whole file.
    accepted(&described(
        "<BaseURL>a</BaseURL><SegmentList><SegmentURL/></SegmentList>",
    ));
}

#[test]
fn an_initialization_section_that_would_be_fetched_as_the_whole_file() {
    let nameless = "neither sourceURL nor range says where it is";
    for section in ["<Initialization/>", "<Initialization sourceURL=''/>"] {
        for base in ["<BaseURL>f.mp4</BaseURL>", "<BaseURL>d/</BaseURL>", ""] {
            for segments in [
                "<SegmentList>\n[]<SegmentURL mediaRange='100-199'/>\
                 <SegmentURL mediaRange='200-299'/></SegmentList>",
                "<SegmentTemplate media='$Number$' duration='4'>\n[]</SegmentTemplate>",
            ] {
                let description = format!("{base}{}", segments.replace("[]", section));
                assert_eq!(reason("Initialization", 3, &description), nameless);
            }
        }
    }
    // The attribute of a template goes before the element.
    accepted(&described(
        "<SegmentTemplate media='$Number$' initialization='i'><Initialization/></SegmentTemplate>",
    ));

    let list = |segment: &str| {
        format!(
            "<BaseURL>f.mp4</BaseURL><SegmentList><Initialization sourceURL='f.mp4'/>\
             <SegmentURL {segment}/></SegmentList>"
        )
    };
    for segment in ["mediaRange='100-199'", "media='f.mp4' mediaRange='100-199'"] {
        assert_eq!(
            reason("SegmentList", 2, &list(segment)),
            "the initialization section is the whole file the segments are in"
        );
    }
    accepted(&described(&list("media='1.mp4' mediaRange='100-199'")));
}

#[test]
fn templates() {
    let of = |attributes: &str| {
        reason(
            "SegmentTemplate",
            2,
            &format!("<SegmentTemplate {attributes}/>"),
        )
    };
    assert_eq!(of("duration='4'"), "media is missing");
    assert_eq!(of("media='$Nummer$'"), "a placeholder that is not known");
    assert_eq!(of("media='a$b'"), "a $ without its partner");
    assert_eq!(
        of("media='$Number%5d$'"),
        "a number format that is not %0Nd"
    );
    // Refused as it is read: with the ten thousand segments that follow from
    // it, there would be nothing left of the memory.
    for number in ["Number%0999999999d", "Time%099999999999999999999d"] {
        assert_eq!(
            of(&format!(
                "media='${number}$' duration='1' endNumber='10000'"
            )),
            "a number format for more than 32 digits"
        );
    }
    for name in ["Number", "Time"] {
        assert_eq!(
            of(&format!("media='a' initialization='${name}$'")),
            "initialization depends on a segment"
        );
    }
    assert_eq!(
        of("media='same.m4s' duration='4'"),
        "media gives every segment the same link"
    );
    assert_eq!(
        of("media='a#$Number$' duration='4'"),
        "media gives every segment the same link"
    );
    assert_eq!(
        of("media='$Time$'"),
        "$Time$ without a duration or a SegmentTimeline"
    );
    assert_eq!(
        of("media='$Time$' duration='4' presentationTimeOffset='4'"),
        "$Time$ with a presentationTimeOffset needs a SegmentTimeline"
    );
    // One segment may well have a fixed link.
    accepted(&described("<SegmentTemplate media='a' duration='10'/>"));
}

#[test]
fn placeholders_the_encoding_has_no_value_for() {
    let text = |attributes: &str, media: &str| {
        format!(
            "<MPD><Period><AdaptationSet><SegmentTemplate media='{media}'/>\
             <Representation {attributes}/></AdaptationSet></Period></MPD>"
        )
    };
    for (attributes, media, expected) in [
        (
            "bandwidth='1'",
            "$RepresentationID$",
            "$RepresentationID$ without an id",
        ),
        ("id='v'", "$Bandwidth$", "$Bandwidth$ without a bandwidth"),
        (
            "id='v' bandwidth='x'",
            "$Bandwidth$",
            "$Bandwidth$ without a bandwidth",
        ),
    ] {
        assert_eq!(
            refused(&text(attributes, media)),
            DashError::InvalidElement {
                line: 1,
                element: "SegmentTemplate",
                reason: expected
            }
        );
    }
}

#[test]
fn timelines() {
    let of = |entries: &str| {
        reason(
            "S",
            3,
            &format!(
                "<SegmentTemplate media='$Time$'><SegmentTimeline>\n{entries}</SegmentTimeline></SegmentTemplate>"
            ),
        )
    };
    assert_eq!(of("<S t='0'/>"), "d is missing");
    assert_eq!(of("<S d='4.5'/>"), "d is not a whole number");
    assert_eq!(of("<S t='-4' d='4'/>"), "t is not a whole number");
    assert_eq!(of("<S d='4' r='x'/>"), "r is not a whole number");
    assert_eq!(of("<S d='4' r='-'/>"), "r is not a whole number");
    assert_eq!(of("<S d='4' n='x'/>"), "n is not a whole number");
    assert_eq!(of("<S d='0' r='1'/>"), "d is 0 and the segment repeats");
    assert_eq!(of("<S d='0' r='-1'/>"), "d is 0 and the segment repeats");
    assert_eq!(
        of("<S d='4' r='-1'/><S d='4'/>"),
        "r is negative and the next S has no t"
    );
    assert_eq!(
        of("<S t='8' d='4' r='-1'/><S t='8' d='4'/>"),
        "r is negative and the next S does not start later"
    );
}

#[test]
fn what_runs_past_64_bits() {
    let max = u64::MAX;
    let times = "the times run past 64 bits";
    let timeline = |entries: &str| {
        format!(
            "<SegmentTemplate media='$Time$'><SegmentTimeline>{entries}</SegmentTimeline></SegmentTemplate>"
        )
    };
    let entry = |entries: &str| reason("S", 2, &timeline(entries));
    assert_eq!(entry(&format!("<S t='{max}' d='1'/>")), times);
    assert_eq!(entry(&format!("<S d='{max}' r='1'/>")), times);
    assert_eq!(
        reason(
            "SegmentTemplate",
            2,
            &format!(
                "<SegmentTemplate media='$Time$' presentationTimeOffset='{max}'><SegmentTimeline>\
                 <S t='{}' d='3' r='-1'/></SegmentTimeline></SegmentTemplate>",
                max - 1
            )
        ),
        times
    );
    let numbers = "the segment numbers run past 64 bits";
    assert_eq!(
        reason(
            "SegmentTemplate",
            2,
            &format!("<SegmentTemplate media='$Number$' duration='1' startNumber='{max}'/>")
        ),
        numbers
    );
    assert_eq!(
        reason(
            "SegmentTemplate",
            2,
            &format!(
                "<SegmentTemplate media='$Number$'><SegmentTimeline><S n='{max}' d='1' r='3'/>\
                 </SegmentTimeline></SegmentTemplate>"
            )
        ),
        numbers
    );
    assert_eq!(
        reason(
            "SegmentList",
            2,
            &format!("<SegmentList startNumber='{max}'><SegmentURL media='a'/></SegmentList>")
        ),
        numbers
    );
    // A period of 500 thousand million years, in ticks as fine as they get.
    let text = format!(
        "<MPD mediaPresentationDuration='PT{max}S'><Period><AdaptationSet>\
         <SegmentTemplate media='$Number$' duration='1' timescale='{max}'/>\
         <Representation/></AdaptationSet></Period></MPD>"
    );
    assert!(matches!(refused(&text), DashError::InvalidElement { .. }));
}

#[test]
fn links() {
    let bad = "https://[::1/x";
    for description in [
        format!("<BaseURL>{bad}</BaseURL>"),
        format!("<SegmentTemplate media='{bad}'/>"),
        format!("<SegmentTemplate media='a' initialization='{bad}'/>"),
        format!("<SegmentList><Initialization sourceURL='{bad}'/></SegmentList>"),
    ] {
        assert_eq!(
            refused(&described(&description)),
            DashError::InvalidUrl { line: 2 },
            "{description}"
        );
    }
    let long = "x".repeat(Limits::MAX_LINK_BYTES + 1);
    for description in [
        format!("<BaseURL>{long}</BaseURL>"),
        format!("<SegmentTemplate media='{long}'/>"),
        format!("<SegmentTemplate media='a' initialization='{long}'/>"),
        format!("<SegmentList><SegmentURL media='{long}'/></SegmentList>"),
    ] {
        assert_eq!(
            refused(&described(&description)),
            DashError::LinkTooLong { line: 2 }
        );
    }
}

#[test]
fn a_bad_link_in_a_list_is_told_when_the_list_is_read() {
    let text = described(
        "<SegmentList><SegmentURL media='a'/>\n<SegmentURL media='https://[::1/x'/></SegmentList>",
    );
    let manifest = parse(&text, &Url::parse("https://media.example/").unwrap()).unwrap();
    let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
    let mut segments = encoding.segments().unwrap();
    assert!(segments.next().unwrap().is_ok());
    assert_eq!(
        segments.next(),
        Some(Err(DashError::InvalidUrl { line: 3 }))
    );
    assert_eq!(segments.next(), None);
}

/// The manifest's own server would answer such a link, and the XML would be
/// saved as a piece of the media.
#[test]
fn a_link_of_a_segment_or_a_section_that_leads_back_to_the_manifest() {
    // The manifest is https://media.example/a/m.mpd.
    let itself = "the link leads back to the manifest itself";
    for link in [
        "m.mpd",
        "?n=1",
        "/a/m.mpd#t",
        "https://media.example/a/m.mpd",
    ] {
        let first = format!("<SegmentTemplate media='{link}'/>");
        assert_eq!(reason("SegmentTemplate", 2, &first), itself, "{link}");
        let section = format!("<SegmentTemplate media='a' initialization='{link}'/>");
        assert_eq!(reason("SegmentTemplate", 2, &section), itself, "{link}");
        let section = format!(
            "<SegmentList>\n<Initialization sourceURL='{link}'/><SegmentURL media='a'/></SegmentList>"
        );
        assert_eq!(reason("Initialization", 3, &section), itself, "{link}");

        // One of a list is told when the list is read.
        let text = described(&format!(
            "<SegmentList><SegmentURL media='a'/>\n<SegmentURL media='{link}'/></SegmentList>"
        ));
        let manifest = parse(&text, &Url::parse("https://media.example/a/m.mpd").unwrap());
        let encoding = &manifest.unwrap().periods[0].adaptation_sets[0].representations[0];
        let segments: Vec<_> = encoding.segments().unwrap().collect();
        assert!(segments[0].is_ok());
        assert_eq!(
            segments[1],
            Err(DashError::InvalidElement {
                line: 3,
                element: "SegmentURL",
                reason: itself
            })
        );
    }
    accepted(&described("<SegmentTemplate media='n.mpd'/>"));
}

#[test]
fn a_section_and_a_later_segment_that_are_one_file() {
    let read = |section: &str, segments: &str| {
        let text = described(&format!(
            "<BaseURL>f.mp4</BaseURL><SegmentList><Initialization {section}/>{segments}</SegmentList>"
        ));
        let manifest = parse(&text, &Url::parse("https://media.example/a/m.mpd").unwrap());
        let encoding = &manifest.unwrap().periods[0].adaptation_sets[0].representations[0];
        let segments: Vec<_> = encoding.segments().unwrap().collect();
        let refused = |segment: &Result<_, DashError>| match segment {
            Ok(_) => None,
            Err(DashError::InvalidElement {
                element: "SegmentURL",
                reason,
                ..
            }) => Some(*reason),
            Err(other) => panic!("{other}"),
        };
        segments.iter().map(refused).collect::<Vec<_>>()
    };
    // Only the first segment is another file.
    assert_eq!(
        read(
            "sourceURL='f.mp4'",
            "<SegmentURL media='a.mp4'/><SegmentURL mediaRange='100-199'/><SegmentURL media='f.mp4'/>"
        ),
        [
            None,
            Some("the initialization section is the whole file the segments are in"),
            Some("the initialization section is the whole file the segments are in"),
        ]
    );
    assert_eq!(
        read(
            "range='0-99'",
            "<SegmentURL mediaRange='100-199'/><SegmentURL media='f.mp4'/><SegmentURL media='b.mp4'/>"
        ),
        [
            None,
            Some("a segment is the whole file the initialization section is in"),
            None,
        ]
    );
    // In the first of several it is told at once.
    assert_eq!(
        reason(
            "SegmentList",
            2,
            "<BaseURL>f.mp4</BaseURL><SegmentList><Initialization range='0-99'/>\
             <SegmentURL media='f.mp4'/><SegmentURL media='b.mp4'/></SegmentList>"
        ),
        "a segment is the whole file the initialization section is in"
    );
}
