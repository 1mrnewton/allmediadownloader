//! Reading SRT, the way it is found.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_subtitles::{At, ErrorKind, read_srt};
use support::check;

#[test]
fn files() {
    check(
        &[
            ("nothing", "", &[], 0),
            ("only empty lines", "\u{feff}\r\n \n", &[], 0),
            (
                "as it should be",
                "1\n00:00:01,000 --> 00:00:02,000\na\nb\n\n2\n00:00:03,000 --> 00:00:04,000\nc\n",
                &["1000-2000 a/b", "3000-4000 c"],
                0,
            ),
            (
                "CRLF, a byte-order mark and dots",
                "\u{feff}1\r\n00:00:01.000 --> 00:00:02.000\r\na\r\nb\r\n\r\n2\r\n\
                 00:00:03.5 --> 00:00:04\r\nc",
                &["1000-2000 a/b", "3500-4000 c"],
                0,
            ),
            (
                "a lone CR",
                "1\r00:00:01,000 --> 00:00:02,000\ra\r\r2\r00:00:03,000 --> 00:00:04,000\rc\r",
                &["1000-2000 a", "3000-4000 c"],
                0,
            ),
            (
                "no numbers",
                "00:00:01,000 --> 00:00:02,000\na\n\n00:00:03,000 --> 00:00:04,000\nc\n",
                &["1000-2000 a", "3000-4000 c"],
                0,
            ),
            (
                "some numbers",
                "7\n00:00:01,000 --> 00:00:02,000\na\n\n00:00:03,000 --> 00:00:04,000\nc\n\n\
                 9\n00:00:05,000 --> 00:00:06,000\ne\n",
                &["1000-2000 a", "3000-4000 c", "5000-6000 e"],
                0,
            ),
            (
                "an empty line between the lines of a cue",
                "1\n00:00:01,000 --> 00:00:02,000\na\n\nb\n\n\n2\n00:00:03,000 --> 00:00:04,000\nc\n",
                &["1000-2000 a/b", "3000-4000 c"],
                0,
            ),
            (
                "empty lines around the times",
                "1\n\n00:00:01,000 --> 00:00:02,000\n\na\n\n2\n\n00:00:03,000 --> 00:00:04,000\n\nc\n",
                &["1000-2000 a", "3000-4000 c"],
                0,
            ),
            (
                "no empty line between the cues",
                "1\n00:00:01,000 --> 00:00:02,000\na\n2\n00:00:03,000 --> 00:00:04,000\nc\n",
                &["1000-2000 a", "3000-4000 c"],
                0,
            ),
            (
                "words that are a number",
                "1\n00:00:01,000 --> 00:00:02,000\n2\nand 3\n\n2\n00:00:03,000 --> 00:00:04,000\n3\n\n\
                 3\n00:00:05,000 --> 00:00:06,000\n10\n\n00:00:07,000 --> 00:00:08,000\ne\n",
                &[
                    "1000-2000 2/and 3",
                    "3000-4000 3",
                    "5000-6000 10",
                    "7000-8000 e",
                ],
                0,
            ),
            (
                "two files behind each other",
                "1\n00:00:01,000 --> 00:00:02,000\na\n\n\u{feff}1\n00:00:03,000 --> 00:00:04,000\nc\n",
                &["1000-2000 a", "3000-4000 c"],
                0,
            ),
            (
                "a place on the screen behind the times",
                "1\n00:00:01,000 --> 00:00:02,000  X1:201 X2:516 Y1:397 Y2:423\na\n",
                &["1000-2000 a"],
                0,
            ),
            (
                "no words",
                "1\n00:00:01,000 --> 00:00:02,000\n\n2\n00:00:03,000 --> 00:00:04,000\nc\n",
                &["3000-4000 c"],
                0,
            ),
            (
                "an arrow in the words",
                "1\n00:00:01,000 --> 00:00:02,000\na --> b\n",
                &["1000-2000 a --> b"],
                0,
            ),
            (
                "damaged times: letters, reversed, no arrow, nothing left",
                "1\n00:00:01,000 --> 00:00:02,000\na\n\n2\n00:0x:03,000 --> 00:00:04,000\nx\n\n\
                 3\n00:00:06,000 --> 00:00:05,000\nx\n\n4\n00:00:07,000 00:00:08,000\nx\n\n\
                 5\n#?!\nx\n\n6\nabc --> 00:00:08,000\nx\n\n7\n00:00:09,000 --> 00:00:10,000\ng\n",
                &["1000-2000 a", "9000-10000 g"],
                5,
            ),
        ],
        read_srt,
    );
}

#[test]
fn words() {
    let cases = [
        ("marks", "<i>a</i> <B>b</B> <u>c</u>", "[i|a] [b|b] [u|c]"),
        (
            "ends in the wrong order",
            "<b><i>a</b>b</i>c",
            "[bi|a][i|b]c",
        ),
        ("no end", "<i>a\nb", "[i|a/b]"),
        ("an end alone", "a</i>b", "ab"),
        ("other names", "<em>a</em><strong>b</strong >", "[i|a][b|b]"),
        (
            "colours and fonts",
            "<font color=\"#ffff00\" size=14>a</font>",
            "a",
        ),
        ("a break", "a<br>b<br />c", "a/b/c"),
        ("a place", "{\\an8}a", "a"),
        (
            "a place and a fade",
            "{\\an8\\fad(200,200)}a {\\pos(1,2)}b",
            "a b",
        ),
        (
            "marks in a block",
            "{\\i1}a{\\i0}b{\\b1\\u1}c",
            "[i|a]b[bu|c]",
        ),
        (
            "what is no mark",
            "<3 {x} a < b > c <sighs> {",
            "<3 {x} a < b > c <sighs> {",
        ),
        ("a mark over the end of a line", "<i\n>a", "<i/>a"),
        (
            "entities",
            "a &amp; b &lt;i&gt; R&B &amp",
            "a & b <i> R&B &amp",
        ),
    ];
    for (name, written, wanted) in cases {
        let file = format!("1\n00:00:00,000 --> 00:00:01,000\n{written}\n");
        check(
            &[(name, &file, &[&format!("0-1000 {wanted}")], 0)],
            read_srt,
        );
    }
}

#[test]
fn what_is_not_srt() {
    for (text, line) in [
        ("\n\nNot found", 3),
        ("<html>\n<body>12:30 -- 14:00</body>", 1),
    ] {
        let error = read_srt(text).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotSrt, "{text}");
        assert_eq!(error.place.at, At::Line(line));
    }
}

#[test]
fn one_damaged_cue_of_a_hundred() {
    for damage in [
        "00:00:4x,000 --> 00:00:41,000",
        "00:00:40,000 --> 00:00:39,000",
        "00:00:40,000 --> ",
        "00:00:40,000 00:00:41,000",
        "\u{fffd}\u{fffd}",
    ] {
        let mut text = String::new();
        for number in 0..100 {
            let times = format!("00:00:{number},000 --> 00:01:{number},000");
            let times = if number == 40 { damage } else { &times };
            text += &format!("{}\n{times}\nline {number}\n\n", number + 1);
        }
        let subtitles = read_srt(&text).unwrap();
        assert_eq!(subtitles.track.cues.len(), 99, "{damage}");
        assert_eq!(subtitles.left_out, 1, "{damage}");
        let place = subtitles.first_left_out.unwrap();
        assert_eq!(place.at, At::Line(40 * 4 + 2), "{damage}");
        // The cue in front of it has not taken its words.
        assert_eq!(subtitles.track.cues[39].text.words(), "line 39");
    }
}
