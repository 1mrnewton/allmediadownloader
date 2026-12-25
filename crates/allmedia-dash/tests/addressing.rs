//! Every way a manifest says where the bytes are, with the exact links and
//! ranges that must come out.

#![allow(clippy::unwrap_used)]

use allmedia_dash::{
    Addressing, ByteRange, DashError, Representation, Resource, Segment, SegmentBase, Url, parse,
};

const ADDRESS: &str = "https://media.example/show/manifest.mpd";

/// The encodings of a manifest in one list.
fn read(text: &str) -> Vec<Representation> {
    let manifest = parse(text, &Url::parse(ADDRESS).unwrap()).unwrap();
    let periods = manifest.periods.into_iter();
    let sets = periods.flat_map(|period| period.adaptation_sets);
    sets.flat_map(|set| set.representations).collect()
}

/// A manifest of `seconds` with one encoding. `set` stands in the adaptation
/// set, `inner` in the representation.
fn one(seconds: &str, set: &str, inner: &str) -> Representation {
    let text = format!(
        "<MPD mediaPresentationDuration='PT{seconds}S'><Period>\
         <AdaptationSet mimeType='video/mp4'>{set}\
         <Representation id='v' bandwidth='5000'>{inner}</Representation>\
         </AdaptationSet></Period></MPD>"
    );
    read(&text).remove(0)
}

fn list(representation: &Representation) -> Vec<Segment> {
    let segments = representation.segments().unwrap();
    let promised = segments.len();
    let listed: Vec<Segment> = segments.collect::<Result<_, _>>().unwrap();
    assert_eq!(listed.len(), promised);
    assert_eq!(
        representation.addressing.segment_count(),
        Some(promised as u64)
    );
    listed
}

fn links(representation: &Representation) -> Vec<String> {
    let segments = list(representation).into_iter();
    segments.map(|segment| segment.url.to_string()).collect()
}

/// The part of each link after the folder of the manifest.
fn names(representation: &Representation) -> Vec<String> {
    let short = |link: String| {
        link.strip_prefix("https://media.example/show/")
            .unwrap()
            .to_owned()
    };
    links(representation).into_iter().map(short).collect()
}

fn numbers(representation: &Representation) -> Vec<u64> {
    let segments = list(representation).into_iter();
    segments.map(|segment| segment.number).collect()
}

/// The start and duration of each segment.
fn times(representation: &Representation) -> Vec<(f64, f64)> {
    let segments = list(representation).into_iter();
    segments
        .map(|segment| (segment.start.unwrap(), segment.duration.unwrap()))
        .collect()
}

fn init(representation: &Representation) -> Option<Resource> {
    representation.segments().unwrap().initialization().cloned()
}

fn range(offset: u64, length: u64) -> Option<ByteRange> {
    Some(ByteRange { length, offset })
}

// A single file

#[test]
fn a_single_file() {
    let all = read(include_str!("manifests/single.mpd"));
    assert_eq!(
        links(&all[0]),
        ["https://video.media.example/o1/f2/clip.mp4?tag=720&sig=Zm9v"]
    );
    assert!(matches!(all[0].addressing, Addressing::SingleFile(_)));
    let whole = list(&all[1]).remove(0);
    assert_eq!(
        whole.url.as_str(),
        "https://video.media.example/o1/f2/clip-sound.mp4"
    );
    assert_eq!(whole.byte_range, None);
    assert_eq!((whole.start, whole.duration), (Some(0.0), Some(9.6)));
    assert_eq!(init(&all[1]), None);
}

// SegmentBase

fn segment_base(representation: &Representation) -> &SegmentBase {
    match &representation.addressing {
        Addressing::SegmentBase(base) => base,
        other => panic!("expected a SegmentBase, got {other:?}"),
    }
}

#[test]
fn a_file_with_an_index() {
    let all = read(include_str!("manifests/ondemand.mpd"));
    let video = segment_base(&all[0]);
    let link = "https://media.example/show/video-576.mp4?sig=a%2Fb&e=17";
    assert_eq!(video.url.as_str(), link);
    assert_eq!(video.index_range, range(820, 80));
    let section = video.initialization.clone().unwrap();
    assert_eq!(section.url.as_str(), link);
    assert_eq!(section.byte_range, range(0, 820));
    assert_eq!(video.timescale, 12_800);

    // Without the index it is one whole file, which holds its own
    // initialization section: that must not be fetched a second time.
    assert_eq!(links(&all[0]), [link]);
    assert_eq!(list(&all[0])[0].byte_range, None);
    assert_eq!(init(&all[0]), None);

    assert_eq!(
        links(&all[2]),
        ["https://media.example/subtitles/fr.vtt"],
        "a file beside it, without an index"
    );
}

#[test]
fn an_initialization_section_in_another_file_comes_first() {
    let base = one(
        "10",
        "",
        "<BaseURL>v.mp4</BaseURL><SegmentBase indexRange='0-99'>\
         <Initialization sourceURL='v-init.mp4'/></SegmentBase>",
    );
    assert_eq!(names(&base), ["v.mp4"]);
    let section = init(&base).unwrap();
    assert_eq!(
        section.url.as_str(),
        "https://media.example/show/v-init.mp4"
    );
    assert_eq!(section.byte_range, None);
}

#[test]
fn an_index_range_that_cannot_be_read_leaves_the_whole_file() {
    let base = one(
        "10",
        "",
        "<BaseURL>v.mp4</BaseURL><SegmentBase indexRange='100'/>",
    );
    assert_eq!(segment_base(&base).index_range, None);
    assert_eq!(names(&base), ["v.mp4"]);
}

#[test]
fn a_segment_base_is_inherited_attribute_by_attribute() {
    let base = one(
        "10",
        "<SegmentBase timescale='1000' presentationTimeOffset='500' indexRange='1-2'/>",
        "<BaseURL>v.mp4</BaseURL><SegmentBase indexRange='800-899'/>",
    );
    let base = segment_base(&base);
    assert_eq!(base.timescale, 1000);
    assert_eq!(base.presentation_time_offset, 500);
    assert_eq!(base.index_range, range(800, 100));
}

// SegmentList

#[test]
fn a_list_of_files() {
    let files = &read(include_str!("manifests/list.mpd"))[0];
    assert_eq!(
        links(files),
        [
            "https://media.example/show/files/a.m4s",
            "https://media.example/show/files/b.m4s",
            "https://other.example/c.m4s?x=1&y=2",
        ]
    );
    let section = init(files).unwrap();
    assert_eq!(
        section.url.as_str(),
        "https://media.example/show/files/init.mp4"
    );
    assert_eq!(section.byte_range, None);
    assert_eq!(times(files), [(0.0, 10.0), (10.0, 10.0), (20.0, 10.0)]);
    assert_eq!(numbers(files), [1, 2, 3]);
}

#[test]
fn a_list_of_parts_of_one_file() {
    let parts = &read(include_str!("manifests/list.mpd"))[1];
    let file = "https://media.example/show/ranges.mp4";
    assert_eq!(links(parts), [file; 3]);
    let ranges: Vec<_> = list(parts).iter().map(|part| part.byte_range).collect();
    assert_eq!(
        ranges,
        [
            range(862, 69_139),
            range(70_001, 80_000),
            range(150_001, 40_000)
        ]
    );
    let section = init(parts).unwrap();
    assert_eq!(section.url.as_str(), file);
    assert_eq!(section.byte_range, range(0, 862));
    assert_eq!(times(parts), [(0.0, 10.0), (10.0, 10.0), (20.0, 5.0)]);
}

#[test]
fn a_list_on_the_set_serves_every_encoding_in_it() {
    let text = "<MPD><Period><AdaptationSet>\
        <SegmentList duration='5' startNumber='7'><Initialization sourceURL='i.mp4'/>\
        <SegmentURL media='1.m4s'/><SegmentURL media='2.m4s'/></SegmentList>\
        <Representation id='a'><BaseURL>a/</BaseURL></Representation>\
        <Representation id='b'><BaseURL>b/</BaseURL><SegmentList timescale='2'/></Representation>\
        <Representation id='c'><BaseURL>c/</BaseURL><SegmentList><SegmentURL media='only.m4s'/>\
        </SegmentList></Representation>\
        </AdaptationSet></Period></MPD>";
    let all = read(text);
    assert_eq!(names(&all[0]), ["a/1.m4s", "a/2.m4s"]);
    assert_eq!(numbers(&all[0]), [7, 8]);
    assert_eq!(names(&all[1]), ["b/1.m4s", "b/2.m4s"]);
    assert_eq!(times(&all[1]), [(0.0, 2.5), (2.5, 2.5)]);
    assert_eq!(names(&all[2]), ["c/only.m4s"]);
    assert!(init(&all[2]).unwrap().url.path().ends_with("/c/i.mp4"));
}

#[test]
fn a_list_without_times_is_still_a_list() {
    let untimed = one(
        "10",
        "",
        "<SegmentList><SegmentURL media='a'/><SegmentURL media='b'/></SegmentList>",
    );
    assert_eq!(names(&untimed), ["a", "b"]);
    assert_eq!(list(&untimed)[1].start, None);
    assert_eq!(list(&untimed)[1].duration, None);
    assert_eq!(init(&untimed), None);

    // A timeline shorter than the list says nothing about the rest of it,
    // and one without an end covers all of it.
    let short = one(
        "10",
        "",
        "<SegmentList><SegmentTimeline><S d='4'/></SegmentTimeline>\
         <SegmentURL media='a'/><SegmentURL media='b'/></SegmentList>",
    );
    assert_eq!(list(&short)[0].duration, Some(4.0));
    assert_eq!(list(&short)[1].duration, None);
    let open = one(
        "10",
        "",
        "<SegmentList><SegmentTimeline><S d='4' r='-1'/></SegmentTimeline>\
         <SegmentURL media='a'/><SegmentURL media='b'/></SegmentList>",
    );
    assert_eq!(times(&open), [(0.0, 4.0), (4.0, 4.0)]);
}

#[test]
fn a_list_of_one_whole_file_holds_its_own_section() {
    for section in ["range='0-99'", "sourceURL='f.mp4'"] {
        for segment in ["", "media='f.mp4'"] {
            let whole = one(
                "10",
                "",
                &format!(
                    "<BaseURL>f.mp4</BaseURL><SegmentList><Initialization {section}/>\
                     <SegmentURL {segment}/></SegmentList>"
                ),
            );
            assert_eq!(names(&whole), ["f.mp4"]);
            assert_eq!(init(&whole), None, "it would be fetched twice");
        }
    }
}

// SegmentTemplate by number

#[test]
fn whether_the_last_segment_may_be_missing() {
    let missing = |description: &str| {
        let encoding = one("10", "", description);
        let Addressing::SegmentTemplate(template) = &encoding.addressing else {
            panic!("expected a SegmentTemplate");
        };
        template.last_may_be_missing()
    };
    assert!(missing("<SegmentTemplate duration='4' media='$Number$'/>"));
    // These say how many there are, or name each by its time.
    for exact in [
        "<SegmentTemplate duration='4' endNumber='3' media='$Number$'/>",
        "<SegmentTemplate media='$Number$'><SegmentTimeline><S d='4' r='2'/></SegmentTimeline>\
         </SegmentTemplate>",
        "<SegmentTemplate duration='4' media='$Time$'/>",
        "<SegmentTemplate media='a'/>",
    ] {
        assert!(!missing(exact), "{exact}");
    }
}

#[test]
fn a_template_by_number_with_padded_numbers() {
    let all = read(include_str!("manifests/number.mpd"));
    let folder = "https://cdn.media.example/vod/market-day/v720/";
    let expected: Vec<String> = (1..=16)
        .map(|number| format!("{folder}seg-{number:05}.m4s"))
        .collect();
    assert_eq!(links(&all[1]), expected);
    assert_eq!(expected[15], format!("{folder}seg-00016.m4s"));
    assert_eq!(
        init(&all[1]).unwrap(),
        Resource {
            url: Url::parse(&format!("{folder}init.mp4")).unwrap(),
            byte_range: None
        }
    );
    // 63.5 seconds in pieces of 4: the last one is short.
    assert_eq!(times(&all[1])[15], (60.0, 4.0));
    assert_eq!(links(&all[3]).len(), 16);
}

#[test]
fn a_start_number_other_than_one() {
    let template = |start: &str| {
        one(
            "10",
            &format!("<SegmentTemplate duration='4' {start} media='$Number$.m4s'/>"),
            "",
        )
    };
    assert_eq!(names(&template("")), ["1.m4s", "2.m4s", "3.m4s"]);
    let zero = template("startNumber='0'");
    assert_eq!(names(&zero), ["0.m4s", "1.m4s", "2.m4s"]);
    let later = template("startNumber='981'");
    assert_eq!(names(&later), ["981.m4s", "982.m4s", "983.m4s"]);
    assert_eq!(numbers(&later), [981, 982, 983]);
    // The first segment starts with the period, whatever its number.
    assert_eq!(times(&later), [(0.0, 4.0), (4.0, 4.0), (8.0, 4.0)]);
}

#[test]
fn segments_are_counted_in_whole_numbers() {
    let count = |seconds: &str, timing: &str| {
        let set = format!("<SegmentTemplate {timing} media='$Number$'/>");
        list(&one(seconds, &set, "")).len()
    };
    assert_eq!(count("10", "duration='5'"), 2);
    assert_eq!(count("10.000000001", "duration='5'"), 3);
    assert_eq!(count("9.999999999", "duration='5'"), 2);
    // Each of these is an exact multiple that floats get wrong.
    assert_eq!(count("20.02", "timescale='30000' duration='60060'"), 10);
    assert_eq!(count("0.3", "timescale='10' duration='1'"), 3);
    assert_eq!(count("4.35", "timescale='100' duration='1'"), 435);
    assert_eq!(count("0", "duration='5'"), 0);
    // A length from the files of a real packager: 193.68 s in pieces of
    // 179704/90000 s.
    assert_eq!(count("193.680", "timescale='90000' duration='179704'"), 97);
    assert_eq!(count("634.566", "timescale='30' duration='120'"), 159);
}

#[test]
fn an_end_number_ends_the_list() {
    let count = |timing: &str| {
        let set = format!("<SegmentTemplate {timing} media='$Number$'/>");
        numbers(&one("10", &set, ""))
    };
    assert_eq!(count("duration='2' startNumber='3' endNumber='4'"), [3, 4]);
    assert_eq!(count("duration='4' endNumber='9'"), [1, 2, 3]);
    assert_eq!(count("duration='4' startNumber='5' endNumber='4'"), []);
    assert_eq!(count("startNumber='5' endNumber='7'"), [5, 6, 7]);
}

#[test]
fn a_template_without_times_is_one_segment() {
    let single = one(
        "10",
        "<SegmentTemplate initialization='i.mp4' media='$RepresentationID$-$Number$.mp4'/>",
        "",
    );
    assert_eq!(names(&single), ["v-1.mp4"]);
    assert_eq!(times(&single), [(0.0, 10.0)]);
}

#[test]
fn the_time_a_period_starts_at_in_the_media() {
    for (inner, seconds) in [
        ("<BaseURL>f</BaseURL>", 0.0),
        (
            "<BaseURL>f</BaseURL><SegmentBase timescale='1000' presentationTimeOffset='8500'/>",
            8.5,
        ),
        (
            "<SegmentList presentationTimeOffset='8'><SegmentURL media='a'/></SegmentList>",
            8.0,
        ),
        (
            "<SegmentTemplate timescale='10' presentationTimeOffset='25' duration='40' media='$Number$'/>",
            2.5,
        ),
    ] {
        assert_eq!(
            one("8", "", inner).addressing.time_offset(),
            seconds,
            "{inner}"
        );
    }
}

#[test]
fn a_template_for_one_file_lists_it_once() {
    for template in [
        "<SegmentTemplate initialization='all.mp4' media='all.mp4'/>",
        "<SegmentTemplate duration='16' initialization='all.mp4' media='all.mp4'/>",
        "<SegmentTemplate media='all.mp4'>\
         <Initialization sourceURL='all.mp4' range='0-99'/></SegmentTemplate>",
    ] {
        let single = one("16", template, "");
        assert_eq!(names(&single), ["all.mp4"], "{template}");
        assert_eq!(init(&single), None, "{template}");
    }
    let by_id = "<SegmentTemplate duration='16' initialization='$RepresentationID$.mp4' \
                 media='$RepresentationID$.mp4'/>";
    let single = one("16", by_id, "");
    assert_eq!(
        (names(&single), init(&single)),
        (vec!["v.mp4".into()], None)
    );

    // One of several segments cannot be the section as well.
    let numbered = "<SegmentTemplate duration='4' initialization='2.mp4' media='$Number$.mp4'/>";
    let several = one("12", numbered, "");
    let segments: Vec<_> = several.segments().unwrap().collect();
    let good: Vec<bool> = segments.iter().map(Result::is_ok).collect();
    assert_eq!(good, [true, false, true]);
    assert_eq!(
        segments[1],
        Err(DashError::InvalidElement {
            line: 1,
            element: "SegmentTemplate",
            reason: "the initialization section is the whole file the segments are in",
        })
    );
}

#[test]
fn a_fixed_duration_also_gives_times() {
    let template = one(
        "7",
        "<SegmentTemplate timescale='1000' duration='3000' media='$Time$.m4s'/>",
        "",
    );
    assert_eq!(names(&template), ["0.m4s", "3000.m4s", "6000.m4s"]);
}

#[test]
fn every_placeholder_and_the_dollar_itself() {
    let template = one(
        "4",
        "<SegmentTemplate duration='4' \
         media='$RepresentationID$/$$x/$Bandwidth%06d$/$Number%03d$.m4s?a=1&amp;b=%20'/>",
        "",
    );
    assert_eq!(names(&template), ["v/$x/005000/001.m4s?a=1&b=%20"]);
}

// SegmentTemplate by time

#[test]
fn a_hash_in_an_id_does_not_cut_the_links_off() {
    let all = read(
        "<MPD mediaPresentationDuration='PT8S'><Period><AdaptationSet>\
         <SegmentTemplate duration='4' initialization='$RepresentationID$/i.mp4' \
         media='$RepresentationID$/$Number$.m4s'/><Representation id='a#1'/>\
         </AdaptationSet></Period></MPD>",
    );
    assert_eq!(names(&all[0]), ["a%231/1.m4s", "a%231/2.m4s"]);
    assert_eq!(
        init(&all[0]).unwrap().url.as_str(),
        "https://media.example/show/a%231/i.mp4"
    );
}

#[test]
fn a_timeline_with_repeats() {
    let template = one(
        "100",
        "<SegmentTemplate timescale='10' media='$Time$-$Number$.m4s' startNumber='5'>\
         <SegmentTimeline><S t='40' d='20' r='2'/><S d='15'/><S t='200' d='30' r='1'/>\
         </SegmentTimeline></SegmentTemplate>",
        "",
    );
    assert_eq!(
        names(&template),
        [
            "40-5.m4s",
            "60-6.m4s",
            "80-7.m4s",
            "100-8.m4s",
            "200-9.m4s",
            "230-10.m4s"
        ]
    );
    assert_eq!(times(&template)[3], (10.0, 1.5));
    assert_eq!(times(&template)[5], (23.0, 3.0));
}

#[test]
fn a_timeline_that_runs_to_the_end_of_its_period() {
    let all = read(include_str!("manifests/timeline.mpd"));
    // The first period is 30 seconds, up to the start of the second: 14 are
    // written out, 16 are left for pieces of 4.
    assert_eq!(
        names(&all[0]),
        [
            "one/v-3000000/900000.m4s",
            "one/v-3000000/1440000.m4s",
            "one/v-3000000/1980000.m4s",
            "one/v-3000000/2160000.m4s",
            "one/v-3000000/2520000.m4s",
            "one/v-3000000/2880000.m4s",
            "one/v-3000000/3240000.m4s",
        ]
    );
    // Times count from the start of the period, not of the media's clock.
    assert_eq!(times(&all[0])[0], (0.0, 6.0));
    assert_eq!(times(&all[0])[6], (26.0, 4.0));
    assert_eq!(names(&all[1])[0], "one/v-900000/900000.m4s");
    assert!(
        init(&all[1])
            .unwrap()
            .url
            .path()
            .ends_with("/one/v-900000.mp4")
    );
    // The second is the last 10 of 40 seconds.
    assert_eq!(
        names(&all[2]),
        [
            "two/v-3000000/0.m4s",
            "two/v-3000000/4000.m4s",
            "two/v-3000000/8000.m4s"
        ]
    );
}

#[test]
fn a_repeat_up_to_the_next_entry() {
    let template = one(
        "100",
        "<SegmentTemplate media='$Time$'><SegmentTimeline>\
         <S t='0' d='4' r='-1'/><S t='10' d='5'/></SegmentTimeline></SegmentTemplate>",
        "",
    );
    assert_eq!(names(&template), ["0", "4", "8", "10"]);
}

#[test]
fn a_repeat_with_nothing_left_of_the_period() {
    let template = one(
        "8",
        "<SegmentTemplate media='$Time$'><SegmentTimeline>\
         <S t='0' d='4' r='1'/><S d='4' r='-1'/></SegmentTimeline></SegmentTemplate>",
        "",
    );
    assert_eq!(names(&template), ["0", "4"]);
}

#[test]
fn a_timeline_that_numbers_its_own_segments() {
    let template = one(
        "100",
        "<SegmentTemplate media='$Number$'><SegmentTimeline>\
         <S n='10' d='4' r='1'/><S d='4'/><S n='20' d='4' r='1'/></SegmentTimeline>\
         </SegmentTemplate>",
        "",
    );
    assert_eq!(names(&template), ["10", "11", "12", "20", "21"]);
    assert_eq!(numbers(&template), [10, 11, 12, 20, 21]);
}

#[test]
fn an_empty_timeline_is_an_empty_list() {
    let template = one(
        "100",
        "<SegmentTemplate media='$Time$'><SegmentTimeline/></SegmentTemplate>",
        "",
    );
    assert_eq!(names(&template), [""; 0]);
}

#[test]
fn segments_outside_the_period_are_listed_with_their_time() {
    let template = one(
        "4",
        "<SegmentTemplate presentationTimeOffset='6' media='$Time$'><SegmentTimeline>\
         <S t='0' d='4' r='3'/></SegmentTimeline></SegmentTemplate>",
        "",
    );
    let starts: Vec<f64> = times(&template).iter().map(|time| time.0).collect();
    assert_eq!(starts, [-6.0, -2.0, 2.0, 6.0]);
}

// Inheritance

#[test]
fn a_template_is_put_together_from_every_level() {
    let text = "<MPD mediaPresentationDuration='PT12S'><Period>\
        <SegmentTemplate timescale='10' duration='40' startNumber='3' initialization='p-init'/>\
        <AdaptationSet><SegmentTemplate media='$RepresentationID$-$Number$' duration='60'/>\
        <Representation id='a'/>\
        <Representation id='b'><SegmentTemplate initialization='b-init' startNumber='8'/></Representation>\
        <Representation id='c'><SegmentTemplate><SegmentTimeline><S d='120'/></SegmentTimeline>\
        </SegmentTemplate></Representation>\
        <Representation id='d'><BaseURL>d.mp4</BaseURL><SegmentBase indexRange='5-9'/></Representation>\
        </AdaptationSet></Period></MPD>";
    let all = read(text);
    assert_eq!(names(&all[0]), ["a-3", "a-4"]);
    assert!(init(&all[0]).unwrap().url.path().ends_with("/p-init"));
    assert_eq!(names(&all[1]), ["b-8", "b-9"]);
    assert!(init(&all[1]).unwrap().url.path().ends_with("/b-init"));
    assert_eq!(names(&all[2]), ["c-3"]);
    assert_eq!(times(&all[2]), [(0.0, 12.0)]);
    // Another kind of description starts afresh.
    assert_eq!(names(&all[3]), ["d.mp4"]);
    assert_eq!(segment_base(&all[3]).timescale, 1);
}

#[test]
fn a_fixed_duration_further_in_replaces_a_timeline() {
    let text = "<MPD mediaPresentationDuration='PT12S'><Period><AdaptationSet>\
        <SegmentTemplate media='$Number$'><SegmentTimeline><S d='1' r='11'/></SegmentTimeline>\
        </SegmentTemplate>\
        <Representation id='a'/>\
        <Representation id='b'><SegmentTemplate duration='6'/></Representation>\
        </AdaptationSet></Period></MPD>";
    let all = read(text);
    assert_eq!(list(&all[0]).len(), 12);
    assert_eq!(list(&all[1]).len(), 2);
}

#[test]
fn an_initialization_element_inside_a_template() {
    let template = one(
        "4",
        "<SegmentTemplate media='m.m4s'><Initialization sourceURL='i.mp4' range='10-19'/>\
         </SegmentTemplate>",
        "",
    );
    let section = init(&template).unwrap();
    assert_eq!(section.url.as_str(), "https://media.example/show/i.mp4");
    assert_eq!(section.byte_range, range(10, 10));
}

// Live

#[test]
fn a_live_timeline_lists_what_there_is_and_an_open_end_is_said() {
    let all = read(include_str!("manifests/live.mpd"));
    let listed = names(&all[0]);
    assert_eq!(listed.len(), 30);
    assert_eq!(listed[0], "v/324000000.m4s");
    assert_eq!(listed[29], "v/329220000.m4s");
    assert_eq!(
        all[1].segments().err(),
        Some(DashError::UnknownEnd { line: 16 })
    );
    assert_eq!(all[1].addressing.segment_count(), None);
}

#[test]
fn a_recording_without_a_length_has_no_known_end_either() {
    let text = "<MPD><Period><AdaptationSet>\
        <SegmentTemplate duration='4' media='$Number$'/><Representation id='a'/>\
        </AdaptationSet></Period></MPD>";
    assert_eq!(
        read(text)[0].segments().err(),
        Some(DashError::UnknownEnd { line: 1 })
    );
    let open = text.replace(
        " duration='4' media='$Number$'/>",
        " media='$Time$'><SegmentTimeline><S d='4' r='-1'/></SegmentTimeline></SegmentTemplate>",
    );
    assert_eq!(
        read(&open)[0].segments().err(),
        Some(DashError::UnknownEnd { line: 1 })
    );
}

#[test]
fn the_list_is_lazy_and_knows_how_much_is_left() {
    let template = one(
        "100000",
        "<SegmentTemplate duration='1' media='$Number$'/>",
        "",
    );
    let mut segments = template.segments().unwrap();
    assert_eq!(segments.len(), 100_000);
    assert_eq!(segments.next().unwrap().unwrap().number, 1);
    assert_eq!(segments.len(), 99_999);
    let mut late = segments.skip(99_997);
    assert_eq!(late.next().unwrap().unwrap().number, 99_999);
    assert_eq!(late.next().unwrap().unwrap().number, 100_000);
    assert!(late.next().is_none());
}
