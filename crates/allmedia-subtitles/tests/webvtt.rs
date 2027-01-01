//! Reading WebVTT: what the W3C text says about each part of a file.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_subtitles::{At, ErrorKind, read_webvtt};
use support::check;

#[test]
fn files() {
    check(
        &[
            ("a header alone", "WEBVTT", &[], 0),
            ("a header and nothing", "WEBVTT\n\n\n", &[], 0),
            (
                "text behind the header, and lines under it",
                "WEBVTT - a title\nKind: captions\nLanguage: en\n\n00:01.000 --> 00:02.000\na",
                &["1000-2000 a"],
                0,
            ),
            (
                "a byte-order mark",
                "\u{feff}WEBVTT\n\n00:01.000 --> 00:02.000\na\n",
                &["1000-2000 a"],
                0,
            ),
            (
                "CRLF",
                "WEBVTT\r\n\r\n00:01.000 --> 00:02.000\r\na\r\nb\r\n\r\n00:03.000 --> 00:04.000\r\nc\r\n",
                &["1000-2000 a/b", "3000-4000 c"],
                0,
            ),
            (
                "a lone CR",
                "WEBVTT\r\r00:01.000 --> 00:02.000\ra\rb\r\r00:03.000 --> 00:04.000\rc\r",
                &["1000-2000 a/b", "3000-4000 c"],
                0,
            ),
            (
                "a cue right under the header",
                "WEBVTT\n00:01.000 --> 00:02.000\na\n",
                &["1000-2000 a"],
                0,
            ),
            (
                "names of cues, one of them a number",
                "WEBVTT\n\n1\n00:01.000 --> 00:02.000\na\n\nintro - x\n00:02.000 --> 00:03.000\nb\n",
                &["1000-2000 a", "2000-3000 b"],
                0,
            ),
            (
                "with hours and without",
                "WEBVTT\n\n01:00:01.000 --> 01:00:02.000\nb\n\n59:59.999 --> 01:00:00.000\na\n\n\
                 123:00:00.000 --> 123:00:01.000\nc\n",
                &[
                    "3599999-3600000 a",
                    "3601000-3602000 b",
                    "442800000-442801000 c",
                ],
                0,
            ),
            (
                "settings, and no space around the arrow",
                "WEBVTT\n\n00:01.000 --> 00:02.000 line:0 position:20%,line-left size:60% align:start\na\n\n\
                 00:02.000-->00:03.000\tregion:fred vertical:rl\nb\n",
                &["1000-2000 a", "2000-3000 b"],
                0,
            ),
            (
                "comments, styles and regions",
                "WEBVTT\n\nSTYLE\n::cue(b) { color: red }\n\nREGION\nid:fred\nwidth:40%\n\n\
                 NOTE one line\n\nNOTE\nseveral\nlines\n\n00:01.000 --> 00:02.000\na\n\nNOTE x\n\n\
                 STYLE\ntoo late, and still no cue\n",
                &["1000-2000 a"],
                0,
            ),
            (
                "a cue without an empty line in front of it",
                "WEBVTT\n\n00:01.000 --> 00:02.000\na\n00:03.000 --> 00:04.000\nb\n",
                &["1000-2000 a", "3000-4000 b"],
                0,
            ),
            (
                "a cue with nothing to show is no damage",
                "WEBVTT\n\n00:01.000 --> 00:02.000\n\n00:02.000 --> 00:03.000\n<c></c>&nbsp;\n",
                &[],
                0,
            ),
            (
                "cues in the wrong order, and two at once",
                "WEBVTT\n\n00:03.000 --> 00:04.000\nc\n\n00:01.000 --> 00:09.000\na\n\n\
                 00:01.000 --> 00:02.000\nb\n",
                &["1000-9000 a", "1000-2000 b", "3000-4000 c"],
                0,
            ),
            (
                "a map is passed over",
                "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n00:01.000 --> 00:02.000\na\n",
                &["1000-2000 a"],
                0,
            ),
            (
                "damaged times: a comma, too short, reversed, of no length",
                "WEBVTT\n\n00:01,000 --> 00:02,000\nx\n\n1:02.000 --> 1:03.000\nx\n\n\
                 00:02.000 --> 00:01.000\nx\n\n00:02.000 --> 00:02.000\nx\n\n-->\nx\n\n\
                 00:05.000 --> 00:06.000\na\n",
                &["5000-6000 a"],
                5,
            ),
            (
                "words that belong to no cue",
                "WEBVTT\n\n00:01.000 --> 00:02.000\na\n\nlost words\nmore\n\n00:02.000 --> 00:03.000\nb\n",
                &["1000-2000 a", "2000-3000 b"],
                1,
            ),
        ],
        read_webvtt,
    );
}

#[test]
fn words() {
    let cases = [
        ("plain", "a  b\nc", "a  b/c"),
        ("marks", "<b>a</b> <i>b</i> <u>c</u>", "[b|a] [i|b] [u|c]"),
        (
            "marks inside marks",
            "<b>a<i>b<u>c</u></i></b>d",
            "[b|a][bi|b][biu|c]d",
        ),
        ("the same mark twice", "<i>a<i>b</i>c</i>d", "[i|abc]d"),
        ("a mark over two lines", "<i>a\nb</i>\nc", "[i|a/b/]c"),
        ("a mark that does not end", "a <i>b", "a [i|b]"),
        // Only the innermost can end.
        (
            "ends in the wrong order",
            "<b><i>a</b>b</i>c",
            "[bi|ab][b|c]",
        ),
        ("an end without a beginning", "a</i>b", "ab"),
        (
            "classes",
            "<c.yellow.bg_blue>a</c> <i.loud>b</i>",
            "a [i|b]",
        ),
        ("a language", "<lang en-GB>a</lang>", "a"),
        ("a speaker", "<v Ann>a</v> b", "[ Ann|a] b"),
        (
            "a speaker with classes and entities",
            "<v.first.loud  Ann &amp;\n Bob>a <i>b</i>",
            "[ Ann & Bob|a ][i Ann & Bob|b]",
        ),
        ("a speaker without a name", "<v>a</v>", "a"),
        ("two speakers", "<v A>a</v>\n<v B>b</v>", "[ A|a/][ B|b]"),
        ("times for karaoke", "a <00:01.500>b", "a b"),
        (
            "ruby",
            "<ruby>漢<rt>kan</rt>字<rt>ji</ruby>x",
            "漢(kan)字(ji)x",
        ),
        ("rt outside of ruby", "a<rt>b</rt>", "ab"),
        ("a tag nobody knows", "a<blink>b</blink><>c", "abc"),
        ("a tag that does not end", "a <i", "a"),
        ("a tag that ends late", "a<b\nc>d", "a[b|d]"),
        (
            "entities",
            "&lt;i&gt; &amp;amp; R&B &lt3 &#x2014; &nope;",
            "<i> &amp; R&B <3 \u{2014} &nope;",
        ),
        ("a zero", "a\0b", "a\u{fffd}b"),
    ];
    for (name, written, wanted) in cases {
        let file = format!("WEBVTT\n\n00:00.000 --> 00:01.000\n{written}\n");
        check(
            &[(name, &file, &[&format!("0-1000 {wanted}")], 0)],
            read_webvtt,
        );
    }
}

#[test]
fn what_is_not_webvtt() {
    for text in [
        "",
        "WEBVT",
        "WEBVTTx\n\n",
        "webvtt\n",
        " WEBVTT",
        "<!DOCTYPE html><title>Not found</title>",
        "1\n00:00:01,000 --> 00:00:02,000\na\n",
    ] {
        let error = read_webvtt(text).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotWebVtt, "{text}");
        assert_eq!(
            error.to_string(),
            "line 1: not WebVTT: it does not begin with WEBVTT"
        );
    }
}

#[test]
fn one_damaged_cue_of_a_hundred() {
    let mut text = "WEBVTT\n".to_owned();
    for number in 0..100 {
        let time = if number == 40 { "00:4x" } else { "00:00" };
        text += &format!("\n{number}\n{time}.{number:03} --> 00:01.{number:03}\nline {number}\n");
    }
    let subtitles = read_webvtt(&text).unwrap();
    assert_eq!(subtitles.track.cues.len(), 99);
    assert_eq!(subtitles.left_out, 1);
    // Its first line is that with its name.
    let place = subtitles.first_left_out.unwrap();
    assert_eq!((place.piece, place.at), (None, At::Line(3 + 40 * 4)));
}

/// Words that a damaged byte has made a part of a tag, or of the line with the
/// times. Nothing is left of the cue, so it is counted.
#[test]
fn a_cue_without_its_words_is_counted() {
    for (cue, left_out) in [
        ("00:01.000 --> 00:02.000\n<v Ann\u{fffd}line 40</v>", 1),
        ("00:01.000 --> 00:02.000\n<i\u{fffd}line 40</i>", 1),
        ("00:01.000 --> 00:02.000\n<3 you", 1),
        ("00:01.000 --> 00:02.000\u{fffd}line 40", 1),
        ("00:01.000 --> 00:02.000 line 40", 1),
        ("00:01.000 --> 00:02.000 line:0\tline 40\n \n", 1),
        // Both is one cue all the same.
        ("00:01.000 --> 00:02.000x\n<3 you", 1),
        // These have nothing to say, and that is no damage.
        ("00:01.000 --> 00:02.000", 0),
        ("00:01.000 --> 00:02.000 line:0 align:start ", 0),
        ("00:01.000 --> 00:02.000\n<i></i><v Ann></v><00:01.500>", 0),
    ] {
        let file = format!("WEBVTT\n\n{cue}\n\n00:03.000 --> 00:04.000\na\n");
        check(&[(cue, &file, &["3000-4000 a"], left_out)], read_webvtt);
    }
    // One that has other words stays.
    for cue in ["a\n<3 you", "<i>a</i> <v Ann\u{fffd}line 40</v>"] {
        let subtitles = read_webvtt(&format!("WEBVTT\n\n00:01.000 --> 00:02.000\n{cue}\n"));
        let subtitles = subtitles.unwrap();
        assert_eq!(subtitles.track.cues[0].text.words(), "a", "{cue}");
        assert_eq!(subtitles.left_out, 0, "{cue}");
    }
}

/// One byte of a cue is replaced, at every place. The others are as they were,
/// and the cue is there or counted.
#[test]
fn a_damaged_byte_anywhere_in_a_cue() {
    for pattern in [
        "{i}\n00:{b}.000 --> 00:{e}.000\n<v Ann>line {i}</v>",
        "00:{b}.000 --> 00:{e}.000 line:0\nline\n<i>{i}</i>",
        "00:{b}.000 --> 00:{e}.000\n{i}",
    ] {
        let cues: Vec<String> = (10..20)
            .map(|number| {
                pattern
                    .replace("{i}", &number.to_string())
                    .replace("{b}", &number.to_string())
                    .replace("{e}", &(number + 1).to_string())
            })
            .collect();
        let read =
            |cues: &[String]| read_webvtt(&format!("WEBVTT\n\n{}\n", cues.join("\n\n"))).unwrap();
        let mut others = read(&cues).track.cues;
        assert_eq!(others.len(), 10);
        others.remove(4);
        for at in 0..cues[4].len() {
            for damage in [
                "\u{fffd}", "", "x", " ", "<", ">", "/", "&", "0", "-", ":", ".", "\n",
            ] {
                let mut cues = cues.clone();
                cues[4].replace_range(at..=at, damage);
                let what = &cues[4];
                let mut damaged = read(&cues);
                let count = damaged.track.cues.len();
                assert!(count + damaged.left_out >= 10, "{what}");
                damaged.track.cues.retain(|cue| others.contains(cue));
                assert_eq!(damaged.track.cues, others, "{what}");
            }
        }
    }
}
