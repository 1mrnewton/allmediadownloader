//! Reading TTML: how a document says when its cues are shown.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_subtitles::{At, Cue, ErrorKind, Subtitles, read_ttml};
use support::check;

/// What every document begins with.
const ROOT: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
    <tt xmlns=\"http://www.w3.org/ns/ttml\" xmlns:tts=\"http://www.w3.org/ns/ttml#styling\" \
    xmlns:ttp=\"http://www.w3.org/ns/ttml#parameter\" xml:lang=\"en\"";

fn body(body: &str) -> String {
    format!("{ROOT}><body>{body}</body></tt>")
}

/// A document that names everything with a prefix, and says who made it.
fn prefixed(body: &str) -> String {
    format!(
        "<tt:tt xmlns:tt='http://www.w3.org/ns/ttml' xmlns:ttm='http://www.w3.org/ns/ttml#metadata'>\
         <tt:head><tt:metadata><ttm:title>x</ttm:title></tt:metadata></tt:head>\
         <tt:body>{body}</tt:body></tt:tt>"
    )
}

#[test]
fn times() {
    let cases: &[(&str, &str, &[&str], usize)] = &[
        (
            "begin and end, begin and dur, both",
            "<div><p begin='00:00:01.000' end='00:00:02.500'>a</p>\
             <p begin='3s' dur='1500ms'>b</p><p begin='5s' dur='9s' end='6s'>c</p></div>",
            &["1000-2500 a", "3000-4500 b", "5000-6000 c"],
            0,
        ),
        (
            "nothing around them but the body",
            "<p begin='1s' end='2s'>a</p>",
            &["1000-2000 a"],
            0,
        ),
        (
            "counted from the element around it, and cut where that ends",
            "<div begin='10s' end='20s'><p begin='1s' end='2s'>a</p><p begin='8s' dur='5s'>b</p>\
             <p end='3s'>c</p><p>d</p><p begin='11s' end='12s'>x</p></div>",
            &[
                "10000-13000 c",
                "10000-20000 d",
                "11000-12000 a",
                "18000-20000 b",
            ],
            1,
        ),
        (
            "one after the other",
            "<div timeContainer='seq' begin='1s'><p dur='1s'>a</p><p dur='2s'>b</p>\
             <p begin='1s' dur='1s'>c</p></div>",
            &["1000-2000 a", "2000-4000 b", "5000-6000 c"],
            0,
        ),
        (
            "spans with times in a cue without",
            "<p><span begin='1s' end='2s'>a</span> <span begin='2s' end='3s'>b<br/>c</span></p>",
            &["1000-2000 a", "2000-3000 b/c"],
            0,
        ),
        (
            "single words of a cue that has its own times",
            "<p begin='1s' end='4s'><span begin='0s' end='1s'>a</span> <span begin='1s'>b</span></p>",
            &["1000-4000 a b"],
            0,
        ),
        (
            "without an end it is not known how long",
            "<p begin='1s'>x</p><p begin='2s' end='3s'>a</p>",
            &["2000-3000 a"],
            1,
        ),
        (
            "times that cannot be read",
            "<p begin='1s' end='zwei'>x</p><p begin='-1s' end='3s'>x</p>\
             <div begin='?'><p begin='1s' end='2s'>x</p></div><p begin='2s' end='3s'>a</p>",
            &["2000-3000 a"],
            3,
        ),
        (
            "tags that are broken",
            "<p begin='1s end='2s'>x</p><p begin='2s' end='3s'>a</p>\
             <p begin='3s' end='4s'>b<p begin='4s' end='5s'><span>c</p></i><p begin=5s end='6s'>d</p>",
            &["2000-3000 a", "3000-4000 b", "4000-5000 c", "5000-6000 d"],
            1,
        ),
        (
            "end tags that are broken",
            "<p begin='1s' end='2s'>a</p<p begin='2s' end='3s'>b</p\n <p begin='3s' end='4s'>\
             <span>c</span</p><p begin='4s' end='5s'>d</ p>",
            &["1000-2000 a", "2000-3000 b", "3000-4000 c", "4000-5000 d"],
            0,
        ),
        (
            "words in no cue count once until the next",
            "<div>? begin='1s' end='2s'><span>a</span> b</p><p begin='2s' end='3s'>b</p>c\
             <x:p begin='3s' end='4s'>c</x:p></div><x:y>d</x:y>",
            &["2000-3000 b", "3000-4000 c"],
            3,
        ),
        (
            "a cue that only has words in an element of somebody else's",
            "<p begin='1s' end='2s'><x:y>a</x:y></p><p begin='2s' end='3s'>b<x:y>c</x:y></p>\
             <p begin='3s' end='4s'><metadata><title>c</title></metadata></p>\
             <p begin='4s' end='5s'></p>",
            &["2000-3000 b"],
            1,
        ),
        (
            "names that are damaged",
            "<div><metadata><title>x</title></metadat><qdiv begin='10s'>\
             <p begin='1s' end='2s'>a<b>b</b></p></div><p begin='20s' end='21s'>c</p>",
            &["11000-12000 ab", "20000-21000 c"],
            0,
        ),
        (
            "metadata without an end",
            "<div><metadata><title>x</title><p begin='1s' end='2s'>a</p></div>\
             <p begin='2s' end='3s'>b</p>",
            &["1000-2000 a", "2000-3000 b"],
            0,
        ),
    ];
    for (name, text, cues, left_out) in cases {
        check(&[(name, &body(text), cues, *left_out)], read_ttml);
    }
}

#[test]
fn frames_and_ticks() {
    for (root, begin, end, cue) in [
        ("", "00:00:01:15", "00:00:02:00", "1500-2000 a"),
        ("ttp:frameRate='25'", "00:00:01:05", "50f", "1200-2000 a"),
        (
            "ttp:frameRate='30' ttp:frameRateMultiplier='1000 1001'",
            "30f",
            "00:01:00:15",
            "1001-60501 a",
        ),
        (
            "ttp:tickRate='10000000'",
            "12345678t",
            "20000000t",
            "1235-2000 a",
        ),
    ] {
        let text = format!(
            "{ROOT} {root}><body><div><p begin='{begin}' end='{end}'>a</p></div></body></tt>"
        );
        check(&[(root, &text, &[cue], 0)], read_ttml);
    }
}

#[test]
fn words() {
    for (name, written, wanted) in [
        ("spaces and lines", "\n   a\n    b <br/>\n  c  ", "a b/c"),
        (
            "kept spaces",
            "<span xml:space='preserve'>a  b\nc</span>",
            "a  b/c",
        ),
        (
            "marks",
            "<span tts:fontStyle='italic'>a</span> <span tts:fontWeight='bold'>b\
             <span tts:textDecoration='underline'>c</span></span>",
            "[i|a] [b|b][bu|c]",
        ),
        (
            "marks that are taken back",
            "<span tts:fontStyle='italic'>a<span tts:fontStyle='normal'>b</span></span>",
            "[i|a]b",
        ),
        (
            "styles by name",
            "<span style='it'>a</span><span style='it strong'>b</span>",
            "[i|a][b|b]",
        ),
        (
            "its own style counts most",
            "<span style='it' tts:fontStyle='normal'>a</span>",
            "a",
        ),
        (
            "entities and data",
            "&lt;i&gt; &amp;amp; R&B <![CDATA[<b>&lt;]]>",
            "<i> &amp; R&B <b>&lt;",
        ),
        (
            "what is not to be read",
            "a<metadata>x<br/>y</metadata><!-- z -->b",
            "ab",
        ),
        (
            "a break with an end tag, or without any",
            "a<br></br>b<br>c",
            "a/b/c",
        ),
        ("a sign that begins no tag", "1 < 2", "1 < 2"),
    ] {
        let text = format!(
            "{ROOT}><head><metadata><p begin='0s' end='1s'>no</p></metadata><styling>\
             <style xml:id='it' tts:fontStyle='italic'/>\
             <style xml:id='strong' style='it' tts:fontWeight='bold' tts:fontStyle='normal'/>\
             </styling></head><body><p begin='0s' end='1s'>{written}</p></body></tt>"
        );
        check(
            &[(name, &text, &[&format!("0-1000 {wanted}")], 0)],
            read_ttml,
        );
    }
}

#[test]
fn other_ways_to_write_the_same() {
    check(
        &[
            (
                "a prefix, a DOCTYPE and an old namespace",
                "\u{feff}<?xml version='1.0'?><!DOCTYPE tt [<!ENTITY x 'yyy'>]>\n\
                 <tt:tt xmlns:tt='http://www.w3.org/2006/10/ttaf1'><tt:body tts:fontStyle='italic'>\
                 <tt:div><tt:p begin='1s' end='2s'>a<tt:br/>&x;</tt:p></tt:div></tt:body></tt:tt> x",
                &["1000-2000 [i|a/&x;]"],
                0,
            ),
            (
                "cut off in the middle",
                "<tt><body><p begin='1s' end='2s'>a</p><p begin='2s' end='3s'>b",
                &["1000-2000 a"],
                1,
            ),
            ("an empty document", "<tt/>", &[], 0),
        ],
        read_ttml,
    );
}

#[test]
fn what_is_not_ttml() {
    for text in ["", "WEBVTT", "<html><tt>x</tt></html>", "<!-- <tt> -->"] {
        let error = read_ttml(text).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotTtml, "{text}");
    }
}

#[test]
fn one_damaged_cue_of_a_hundred() {
    let mut text = "<tt><body>\n".to_owned();
    for number in 0..100 {
        let quote = if number == 40 { "" } else { "'" };
        text += &format!(
            "<p begin='{number}s{quote} end='{}s'>line {number}</p>\n",
            number + 1
        );
    }
    let subtitles = read_ttml(&(text + "</body></tt>")).unwrap();
    assert_eq!(subtitles.track.cues.len(), 99);
    assert_eq!(subtitles.left_out, 1);
    assert_eq!(subtitles.first_left_out.unwrap().at, At::Line(42));
}

/// The cue in front of a broken end tag can be read, and so can the next.
#[test]
fn one_broken_end_tag_of_a_hundred() {
    for damage in ["</p", "</", "</p x", "</q>", ""] {
        let mut text = "<tt><body>\n".to_owned();
        for number in 0..100 {
            let end = if number == 40 { damage } else { "</p>" };
            let next = number + 1;
            text += &format!("<p begin='{number}s' end='{next}s'>line {number}{end}\n");
        }
        let subtitles = read_ttml(&(text + "</body></tt>")).unwrap();
        assert_eq!(subtitles.left_out, 0, "{damage}");
        assert_eq!(subtitles.track.cues.len(), 100, "{damage}");
        for (number, cue) in subtitles.track.cues.iter().enumerate() {
            assert_eq!(cue.text.words(), format!("line {number}"), "{damage}");
        }
    }
}

/// Ways to write cues: what is in front of all of them, one, and what is behind
/// them.
const PATTERNS: &[(&str, &str, &str)] = &[
    (
        "<div>",
        "<p begin='{b}s' end='{e}s'>line {n}</p>\n",
        "</div>",
    ),
    (
        "",
        "<p xml:id='c{n}' begin='{b}s' end='{e}s' region='r'>\
         <span style='s'>line</span><br/><span>{n}</span></p>",
        "",
    ),
    (
        "<div>",
        "<p><span begin='{b}s' end='{e}s'>line {n}</span></p>",
        "</div>",
    ),
    (
        "<div><div>",
        "<p begin='{b}s' dur='1s'><metadata ttm:desc='x'/>line {n}</p>",
        "</div></div>",
    ),
    // All of them in one paragraph.
    (
        "<p>",
        "<span begin='{b}s' end='{e}s'>line {n}</span> ",
        "</p>",
    ),
    (
        "<div>",
        "<p begin='{b}s' end='{e}s'><![CDATA[line {n}]]></p>\n",
        "</div>",
    ),
    (
        "<div>",
        "<p begin='{b}s' end='{e}s'>line {n}<!-- x --></p>\n",
        "</div>",
    ),
    (
        "<div>",
        "<p begin='{b}s' end='{e}s'><!-- x -->line <?x y?><![CDATA[{n}]]></p><!-- z -->\n",
        "</div>",
    ),
    (
        "<p>",
        "<span begin='{b}s' end='{e}s'><!-- x --><![CDATA[line {n}]]></span> ",
        "</p>",
    ),
    (
        "<tt:div>",
        "<tt:p begin='{b}s' end='{e}s'><tt:span>line</tt:span> {n}</tt:p>\n",
        "</tt:div>",
    ),
    // Metadata and animation, in front of each cue and inside of it.
    (
        "<div>",
        "<metadata><ttm:desc>x</ttm:desc></metadata>\
         <p region='r' begin='{b}s' end='{e}s'>line {n}</p>\n",
        "</div>",
    ),
    (
        "<div><ttm:desc>x</ttm:desc>",
        "<ttm:desc>x</ttm:desc><p begin='{b}s' end='{e}s'>line {n}</p>\
         <set tts:color='red'/>\n",
        "</div>",
    ),
    (
        "<div>",
        "<p begin='{b}s' end='{e}s'><metadata>x</metadata><set tts:color='red'/>line {n}</p>",
        "</div>",
    ),
    (
        "<tt:div>",
        "<tt:metadata><ttm:desc>x</ttm:desc></tt:metadata>\
         <tt:p begin='{b}s' end='{e}s'>line {n}</tt:p><tt:set tts:color='red'/>\n",
        "</tt:div>",
    ),
    (
        "<p>",
        "<metadata>x</metadata><x:y></x:y><span begin='{b}s' end='{e}s'>line {n}</span> ",
        "</p>",
    ),
    (
        "",
        "<div region='r' begin='{b}s' end='{e}s'><metadata>x</metadata><p>line {n}</p></div>\n",
        "",
    ),
    // Each in a part of its own.
    (
        "",
        "<div begin='{b}s' end='{e}s'><p>line {n}</p></div>\n",
        "",
    ),
    // Several in each paragraph, and one that is whole, with times for its
    // words.
    (
        "<div>",
        "<p region='r'><span begin='{b}s' end='{b}.5s'>line {n}</span> \
         <span begin='{b}.5s' end='{e}s'>and {n}</span></p>\n",
        "</div>",
    ),
    (
        "<div>",
        "<p begin='{b}s' end='{e}s'><span begin='0s' end='1s'>line</span> <span>{n}</span></p>\n",
        "</div>",
    ),
];

/// What a byte is replaced by.
const DAMAGE: [&str; 18] = [
    "\u{fffd}", "", "x", " ", "<", ">", "/", "'", "\"", "&", "0", "?", "!", "-", "[", "]", "=", ":",
];

/// Ten cues, each in its own text.
fn ten(pattern: &str) -> Vec<String> {
    (0..10)
        .map(|number| {
            pattern
                .replace("{b}", &(number + 10).to_string())
                .replace("{e}", &(number + 11).to_string())
                .replace("{n}", &number.to_string())
        })
        .collect()
}

/// Reads cues that are written like this, in the document that fits them.
fn read_like(pattern: &str, cues: &str) -> Subtitles {
    let text = if pattern.contains("<tt:") {
        prefixed(cues)
    } else {
        body(cues)
    };
    read_ttml(&text).unwrap()
}

/// One byte of a cue's own markup is replaced, at every place and by all kinds
/// of signs. The other cues are not touched by it, and the cue itself is there or
/// counted.
#[test]
fn a_damaged_byte_anywhere_in_a_cue() {
    const DAMAGED: usize = 4;
    for (open, pattern, close) in PATTERNS {
        // Whether there is more to a cue than its paragraph.
        let is_paragraph = pattern.starts_with("<p begin") || pattern.starts_with("<tt:p ");
        let has_word_times = pattern.contains("begin='0s'");
        let has_more = has_word_times || !(is_paragraph && pattern.trim_end().ends_with("p>"));
        let written = ten(pattern);
        let read =
            |written: &[String]| read_like(pattern, &format!("{open}{}{close}", written.concat()));
        let whole = read(&written);
        // Two share their second, or one has it.
        let count = if pattern.contains(".5s") { 20 } else { 10 };
        assert_eq!((whole.track.cues.len(), whole.left_out), (count, 0));
        let whole = whole.track.cues;

        let cue = &written[DAMAGED];
        for at in 0..cue.trim_end().len() {
            for damage in DAMAGE {
                let mut written = written.clone();
                written[DAMAGED].replace_range(at..=at, damage);
                let what = &written[DAMAGED];
                let damaged = read(&written);
                let cues = damaged.track.cues;
                let missing: Vec<&Cue> = whole.iter().filter(|cue| !cues.contains(cue)).collect();
                assert!(missing.len() <= 1, "{what}: {missing:?}");
                let changed = cues.iter().find(|cue| !whole.contains(cue));
                // It is there, perhaps with other words, or it is counted.
                // What is left of a tag can be words of no cue, or of a
                // paragraph that has no time of its own. They count as well.
                let wanted = usize::from(!missing.is_empty() && changed.is_none());
                let most = wanted + usize::from(has_more);
                assert!((wanted..=most).contains(&damaged.left_out), "{what}");
                let Some(own) = missing.first() else {
                    continue;
                };
                assert_eq!(own.start / 1000, 10 + DAMAGED as u64, "{what}");
                // A byte that is no UTF-8 is known for one, so it does not
                // lead to a wrong time, but for one on an element around it.
                let is_own = damage == "\u{fffd}" && !pattern.starts_with("<div");
                if let Some(changed) = changed.filter(|_| is_own) {
                    let times = (changed.start, changed.end);
                    assert_eq!(times, (own.start, own.end), "{what}");
                }
            }
        }
    }
}

/// The same for what is around all cues and has no times itself. None of them
/// is touched by it.
#[test]
fn a_damaged_byte_anywhere_in_front_of_the_cues() {
    let paragraph = (
        "<p region='r'>",
        "<span begin='{b}s' end='{e}s'>line {n}</span>",
        "</p>",
    );
    for (open, pattern, close) in PATTERNS.iter().chain([&paragraph]) {
        let cues = ten(pattern).concat() + close;
        let whole = read_like(pattern, &format!("{open}{cues}")).track.cues;
        for at in 0..open.len() {
            for damage in DAMAGE {
                let mut open = (*open).to_owned();
                open.replace_range(at..=at, damage);
                let damaged = read_like(pattern, &format!("{open}{cues}"));
                assert_eq!(damaged.track.cues, whole, "{open}{pattern}");
                // What is left of the tag can be words.
                assert!(damaged.left_out <= 1, "{open}{pattern}");
            }
        }
    }
}

/// A hundred cues in a document like this, with one byte of it damaged. Gives
/// the numbers of those that are read at their time, and how many are left out.
fn hundred(cue: &str, around: fn(&str) -> String, from: &str, to: &str) -> (Vec<u64>, usize) {
    let cues: String = (0..100)
        .map(|number| {
            cue.replace("{b}", &number.to_string())
                .replace("{e}", &(number + 1).to_string())
        })
        .collect();
    let text = around(&cues);
    assert!(text.contains(from), "{from}");
    let subtitles = read_ttml(&text.replacen(from, to, 1)).unwrap();
    let cues = subtitles.track.cues.iter();
    let read = cues.filter(|cue| {
        cue.end == cue.start + 1000 && cue.text.words() == format!("line {}", cue.start / 1000)
    });
    let read = read.map(|cue| cue.start / 1000).collect();
    (read, subtitles.left_out)
}

/// The root is `tt`, and so is what is left of `tt:p` and of `ttm:title`.
#[test]
fn a_name_that_is_cut_to_that_of_the_root() {
    const CUE: &str = "<tt:p begin='{b}s' end='{e}s'>line {b}</tt:p>\n";
    let plain = |cues: &str| {
        let text = prefixed(cues);
        let text = text.replace("<tt:", "<").replace("</tt:", "</");
        text.replace("xmlns:tt=", "xmlns=")
    };
    let all: Vec<u64> = (0..100).collect();
    let others: Vec<u64> = (0..100).filter(|number| *number != 40).collect();
    for sign in [" ", "/", "\"", "'", "="] {
        let (read, left_out) = hundred(
            CUE,
            prefixed,
            "<tt:p begin='40s'",
            &format!("<tt{sign}p begin='40s'"),
        );
        assert_eq!((&read, left_out), (&others, 1), "{sign}");
    }
    for sign in [" ", "/", "\"", "=", ">", "<", "\u{fffd}"] {
        for end in [
            format!("</tt{sign}:title>"),
            format!("</tt{sign}title>"),
            format!("</ttm{sign}title>"),
        ] {
            for around in [plain, prefixed] {
                let (read, left_out) = hundred(CUE, around, "</ttm:title>", &end);
                assert_eq!((&read, left_out), (&all, 0), "{end}");
            }
        }
    }
}

/// The root does end when it is the last tag, whatever is still open.
#[test]
fn the_end_of_the_root_ends_the_last_cue() {
    for (end, left_out) in [("</tt>\n", 0), ("</tt x>", 1), ("", 1)] {
        let text = format!("<tt><p begin='1s' end='2s'>a</p><p begin='2s' end='3s'>b{end}");
        let subtitles = read_ttml(&text).unwrap();
        assert_eq!(subtitles.left_out, left_out, "{end}");
        assert_eq!(subtitles.track.cues.len(), 2 - left_out, "{end}");
    }
}

/// The next part begins when the one that did not end is over.
#[test]
fn a_timed_part_without_its_end() {
    for cue in [
        "<div begin='{b}s' end='{e}s'><p>line {b}</p></div>",
        "<div begin='{b}s' dur='1s'><div><p>line {b}</p></div></div>",
    ] {
        for damage in ["</di\u{fffd}>", "</div", "<div>", "< /div>", ""] {
            let from = "line 40</p></div>";
            let to = format!("line 40</p>{damage}");
            let (read, _) = hundred(cue, body, from, &to);
            assert_eq!(read, (0..100).collect::<Vec<_>>(), "{cue} {damage}");
        }
    }
    // One that is not over yet has the next inside it.
    check(
        &[(
            "a part inside a part",
            &body(
                "<div begin='10s' end='20s'><div begin='5s' end='30s'><p>a</p></div>\
                 <div begin='1s' end='2s'><p>b</p></div></div>",
            ),
            &["11000-12000 b", "15000-20000 a"],
            0,
        )],
        read_ttml,
    );
}

/// A tag around the cues that has lost its end has not lost their times with
/// it, unless it had some itself.
#[test]
fn a_broken_tag_around_the_cues() {
    const CUE: &str = "<p begin='{b}s' end='{e}s'>line {b}</p>\n";
    let around: fn(&str) -> String = |cues| {
        format!("<tt xmlns='x' xml:lang='en'><body style='legend'><div>{cues}</div></body></tt>")
    };
    let timed: fn(&str) -> String =
        |cues| format!("<tt><body xml:id='s' begin='0s'>{cues}</body></tt>");
    let all: Vec<u64> = (0..100).collect();
    for (from, to) in [
        ("'en'>", "'en>"),
        ("'en'>", "'en'"),
        ("='x'", "=x'"),
        // It has the name of a time in it, and is none.
        ("'legend'>", "'legend>"),
        ("<div>", "<div"),
    ] {
        assert_eq!(hundred(CUE, around, from, to), (all.clone(), 0), "{to}");
    }
    for (from, to) in [("'s'", "'s"), ("'0s'>", "'0s>")] {
        assert_eq!(hundred(CUE, timed, from, to), (vec![], 100), "{to}");
    }
}

/// The spans with times are the cues, and not their paragraph. So they are there
/// without it.
#[test]
fn a_broken_paragraph_around_the_cues() {
    const CUE: &str = "<span begin='{b}s' end='{e}s'>line {b}</span> ";
    let plain: fn(&str) -> String = |cues| body(&format!("<p>{cues}</p>"));
    let styled: fn(&str) -> String = |cues| body(&format!("<p style='legend'>{cues}</p>"));
    let all: Vec<u64> = (0..100).collect();
    for (around, from, to) in [
        (plain, "<p>", "<\u{fffd}p>"),
        (plain, "<p>", "<\u{fffd}>"),
        (plain, "<p>", "p>"),
        (plain, "<p>", "<p"),
        (styled, "<p style", "<p:style"),
        (styled, "'legend'>", "'legend>"),
        (styled, "'legend'>", "'legend'"),
    ] {
        let (read, left_out) = hundred(CUE, around, from, to);
        assert_eq!(read, all, "{to}");
        assert!(left_out <= 1, "{to}");
    }

    // With times that they count from, they cannot be read, and are counted.
    let timed: fn(&str) -> String = |cues| body(&format!("<p begin='10s'>{cues}</p>"));
    for (from, to, more) in [
        ("<p begin", "\u{fffd}p begin", 1),
        ("<p begin", "<! begin", 0),
        ("'10s'>", "'10s>", 0),
        ("'10s'>", "'10s'", 0),
    ] {
        assert_eq!(hundred(CUE, timed, from, to), (vec![], 100 + more), "{to}");
    }

    // When it says when it ends, the times in it are those of its words.
    for damage in ["\u{fffd}p", "<\u{fffd}", "</", "<!", "<q", "<p:x"] {
        let text = body(&format!(
            "{damage} begin='1s' end='3s'><span begin='0s' end='1s'>a</span>\
             <span begin='1s' end='2s'>b</span></p>\
             <p><span begin='3s' end='4s'>c</span></p>"
        ));
        check(&[(damage, &text, &["3000-4000 c"], 1)], read_ttml);
    }
}

/// Metadata and animation stand between the cues of good files. Without their
/// end they take none of them.
#[test]
fn metadata_without_its_end() {
    const CUE: &str = "<p begin='{b}s' end='{e}s'>line {b}</p>\n";
    let first: fn(&str) -> String = |cues| {
        body(&format!(
            "<div><metadata><ttm:desc>x</ttm:desc></metadata>{cues}</div>"
        ))
    };
    let styled: fn(&str) -> String = |cues| {
        let text = body(&format!("<div region='r'>{cues}</div>"));
        text.replace("<body>", "<body style='s'>")
    };
    let all: Vec<u64> = (0..100).collect();
    for (around, from, to) in [
        (first, "</metadata>", "\u{fffd}/metadata>"),
        (first, "</metadata>", "<\u{fffd}metadata>"),
        (first, "</metadata>", "<metadata>"),
        (first, "<metadata>", "<metadata \u{fffd}>"),
        (styled, "<body style", "<body:style"),
        (styled, "<div region", "<div:region"),
        (body, "<p begin='40s'", "<metadata>x<p begin='40s'"),
        (
            body,
            "<p begin='40s'",
            "<ttm:desc>x</ttm:desc <p begin='40s'",
        ),
        (
            body,
            "<p begin='40s'",
            "<set tts:color='red'\u{fffd}><p begin='40s'",
        ),
    ] {
        assert_eq!(hundred(CUE, around, from, to), (all.clone(), 0), "{to}");
    }
    // One in front of every cue, and cues that have their times from around
    // them, or have another prefix than the root.
    for cue in [
        "<metadata>x</metadata><p begin='{b}s' end='{e}s'>line {b}</p>",
        "<div begin='{b}s' end='{e}s'><metadata>x</metadata><p>line {b}</p></div>",
        "<div begin='{b}s' end='{e}s'><metadata>x</metadata><div><p>line {b}</p></div></div>",
        "<metadata>x</metadata><t:p begin='{b}s' end='{e}s'>line {b}</t:p>",
        "<p><metadata>x</metadata><span begin='{b}s' end='{e}s'>line {b}</span></p>",
    ] {
        let (read, _) = hundred(cue, body, "</metadata>", "</metadat\u{fffd}>");
        // The first is the damaged one.
        assert_eq!(read, all, "{cue}");
    }
    // Another language in it has no say about names with TTML's own prefix.
    let cue = "<tt:div begin='{b}s' end='{e}s'><tt:metadata xmlns='x'>x</tt:metadata>\
               <tt:p>line {b}</tt:p></tt:div>";
    let (read, _) = hundred(cue, prefixed, "x</tt:metadata><tt:p", "x<tt:p");
    assert_eq!(read, all);
}

/// What a whole element of metadata says is not for the screen, also when it
/// has the names of another language in it.
#[test]
fn metadata_with_its_end() {
    const HTML: &str = "xmlns='http://www.w3.org/1999/xhtml'";
    for metadata in [
        format!("<metadata><p {HTML}>x</p></metadata>"),
        format!("<metadata><div {HTML}><p>x <span>x</span></p></div></metadata>"),
        "<metadata><h:div><h:p>x</h:p></h:div></metadata>".to_owned(),
        "<metadata><ttm:desc>x<br/>x</ttm:desc></metadata>".to_owned(),
        // The language is named further out.
        format!("<metadata {HTML}><p>x</p></metadata>"),
        format!("<metadata {HTML}><div><p>x <span>x</span></p></div></metadata>"),
        format!("<metadata><ttm:desc {HTML}><p>x</p></ttm:desc></metadata>"),
        format!("<ttm:desc {HTML}><p>x</p></ttm:desc>"),
    ] {
        let text = body(&format!(
            "<div begin='1s' end='9s'>{metadata}<p>a</p></div>"
        ));
        check(&[(&metadata, &text, &["1000-9000 a"], 0)], read_ttml);
    }
}

/// Words behind the name of an end tag without its `>` are lost with it.
#[test]
fn words_in_an_end_tag() {
    for (written, cues, left_out) in [
        // Here it is the `<` that is missing.
        (
            "<metadata>k\u{fffd}/metadata>line 40<span></span>",
            &[][..],
            1,
        ),
        ("<metadata>k</metadata line 40", &[], 1),
        ("<span></span line 40", &[], 1),
        ("a<br></br line 40", &["1000-2000 a"], 0),
        ("<span>line</span 40", &["1000-2000 line"], 0),
        ("<metadata>k</metadata >", &[], 0),
        ("<span></span\n>", &[], 0),
    ] {
        let text = body(&format!("<p begin='1s' end='2s'>{written}</p>"));
        check(&[(written, &text, cues, left_out)], read_ttml);
    }
    check(
        &[(
            "behind a span that is a cue, in a paragraph that is one too",
            &body(
                "<div begin='1s' end='9s'>\
                 <p><span begin='1s' end='2s'>a</span line 40</p></div>",
            ),
            &["2000-3000 a"],
            1,
        )],
        read_ttml,
    );
}

/// What the README says is not undone, so that it stays true.
#[test]
fn damage_that_is_not_undone() {
    check(
        &[
            (
                "the name of a time around cues",
                &body("<div b\u{fffd}gin='10s' end='20s'><p begin='1s' end='2s'>a</p></div>"),
                &["1000-2000 a"],
                0,
            ),
            (
                "the name of a time around spans that are cues",
                &body("<p b\u{fffd}gin='10s'><span begin='1s' end='2s'>a</span></p>"),
                &["1000-2000 a"],
                0,
            ),
            (
                "the beginning of a part with times",
                &body("\u{fffd}div begin='10s'><p begin='1s' end='2s'>a</p></div>"),
                &["1000-2000 a"],
                1,
            ),
            (
                "the end of a span, when the next begins before it is over",
                &body(
                    "<p><span begin='1s' end='5s'>a\u{fffd}/span>\
                     <span begin='2s' end='3s'>b</span></p>",
                ),
                &["1000-5000 a\u{fffd}/span>b"],
                0,
            ),
            (
                "the end of metadata in another language, and cues without times",
                &body(
                    "<div begin='1s' end='2s'><metadata xmlns='x'>x\u{fffd}/metadata>\
                     <p>a</p><p>b</p></div><div begin='2s' end='3s'><p>c</p></div>",
                ),
                &["2000-3000 c"],
                1,
            ),
            (
                "the end of a part that only says when it begins",
                &body(
                    "<div begin='10s'><p begin='0s' end='1s'>a</p></di\u{fffd}>\
                     <div begin='20s'><p begin='0s' end='1s'>b</p></div>",
                ),
                &["10000-11000 a", "30000-31000 b"],
                0,
            ),
            (
                "the beginning of a part inside a part with times",
                &body(
                    "<div begin='10s'><d\u{fffd}v><p begin='0s' end='1s'>a</p></div>\
                     <p begin='1s' end='2s'>b</p></div>",
                ),
                &["1000-2000 b", "10000-11000 a"],
                0,
            ),
            (
                "the end of a comment between two cues, and an arrow in the words",
                &body(
                    "<!-- x -\u{fffd}><p begin='1s' end='2s'>a</p><p begin='2s' end='3s'>b --> c</p>\
                     <p begin='3s' end='4s'>d</p>",
                ),
                &["3000-4000 d"],
                1,
            ),
            (
                "a comment inside a comment",
                &body("<!-- <p begin='1s' end='2s'>a</p><!-- x --> -->"),
                &["1000-2000 a"],
                1,
            ),
            (
                "a paragraph in a comment or a CDATA section of a cue",
                &body(
                    "<p begin='1s' end='2s'>a<!-- <p>x</p> --></p>\
                     <p begin='2s' end='3s'><![CDATA[b</p>]]></p>",
                ),
                &["1000-2000 a", "2000-3000 b"],
                // The paragraph in the comment, and what is left of both.
                3,
            ),
        ],
        read_ttml,
    );
}
