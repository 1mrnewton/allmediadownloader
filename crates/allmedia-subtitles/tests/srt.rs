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
                "empty lines everywhere, and a number is missing",
                "1\n\n00:00:01,000 --> 00:00:02,000\n\nw1\n\n2\n\n00:00:02,000 --> 00:00:03,000\n\nw2\n\n\
                 4\n\n00:00:04,000 --> 00:00:05,000\n\nw3\n\n5\n\n00:00:05,000 --> 00:00:06,000\n\nw4\n\n\
                 6\n\n00:00:06,000 --> 00:00:07,000\n\nw5\n",
                &[
                    "1000-2000 w1",
                    "2000-3000 w2",
                    "4000-5000 w3",
                    "5000-6000 w4",
                    "6000-7000 w5",
                ],
                0,
            ),
            (
                "empty lines everywhere, and numbers from 0",
                "0\n\n00:00:01,000 --> 00:00:02,000\n\nw0\n\n1\n\n00:00:02,000 --> 00:00:03,000\n\nw1\n\n\
                 2\n\n00:00:03,000 --> 00:00:04,000\n\nw2\n",
                &["1000-2000 w0", "2000-3000 w1", "3000-4000 w2"],
                0,
            ),
            (
                "empty lines everywhere, numbers from 10 that start again, and words that are one",
                "10\n\n00:00:01,000 --> 00:00:02,000\n\n7\n\n11\n\n00:00:02,000 --> 00:00:03,000\n\nb\n\n\
                 1\n\n00:00:03,000 --> 00:00:04,000\n\nc\n\n8\n\n2\n\n00:00:04,000 --> 00:00:05,000\n\nd\n",
                &["1000-2000 7", "2000-3000 b", "3000-4000 c/8", "4000-5000 d"],
                0,
            ),
            (
                "an empty line under a number that does not go on, and only there",
                "1\n00:00:01,000 --> 00:00:02,000\na\n\n5\n\n00:00:03,000 --> 00:00:04,000\nb\n\n\
                 6\n00:00:05,000 --> 00:00:06,000\nc\n",
                &["1000-2000 a", "3000-4000 b", "5000-6000 c"],
                0,
            ),
            (
                "empty lines under the numbers and none above, and one is missing",
                "1\n\n00:00:01,000 --> 00:00:02,000\na\n2\n\n00:00:02,000 --> 00:00:03,000\nb\n\
                 4\n\n00:00:04,000 --> 00:00:05,000\nc\n5\n\n00:00:05,000 --> 00:00:06,000\nd\n\
                 6\n\n00:00:06,000 --> 00:00:07,000\ne\n",
                // The first behind the gap could be words.
                &[
                    "1000-2000 a",
                    "2000-3000 b/4",
                    "4000-5000 c",
                    "5000-6000 d",
                    "6000-7000 e",
                ],
                0,
            ),
            (
                "no numbers, and words that look like the next",
                "00:00:01,000 --> 00:00:02,000\n2\n\n00:00:03,000 --> 00:00:04,000\n\n3\n\n\
                 00:00:05,000 --> 00:00:06,000\na\n\n4\nb\n\n00:00:07,000 --> 00:00:08,000\n10:30 - 11:00\n",
                &[
                    "1000-2000 2",
                    "3000-4000 3",
                    "5000-6000 a/4/b",
                    "7000-8000 10:30 - 11:00",
                ],
                0,
            ),
            (
                "damaged times with empty lines everywhere",
                "1\n\n00:00:01,000 --> 00:00:02,000\n\na\n\n2\n\n#?!\n\nx\n\n\
                 3\n\n00:00:03,000 00:00:04,000\n\nx\n\n4\n\n00:00:05,000 --> 00:00:06,000\n\nb\n",
                &["1000-2000 a", "5000-6000 b"],
                2,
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

/// The same with other numbers, or none, and with empty lines everywhere. Only
/// what still looks like times can be told from words there.
#[test]
fn one_damaged_cue_of_a_hundred_and_odd_numbers() {
    /// The number of a cue, counted from 0.
    type NumberOf = fn(usize) -> Option<usize>;
    let layouts: [(&str, NumberOf); 6] = [
        ("from 1", |cue| Some(cue + 1)),
        ("from 0", Some),
        ("from 10", |cue| Some(cue + 10)),
        ("a gap", |cue| Some(cue + 1 + usize::from(cue >= 40))),
        ("again from 1", |cue| Some(cue % 40 + 1)),
        ("none", |_| None),
    ];
    for (name, number_of) in layouts {
        for between in ["\n", "\n\n", "\n \n\n"] {
            for damage in [
                "00:00:4x,000 --> 00:00:41,000",
                "00:00:40,000 00:00:41,000",
                "00:00:40,000 -- 00:00:41,000",
                "00:00:40,000 --> ",
                "x0:00:40,000 --> 00:00:41,000",
                "O0:00:40,000 --> 00:00:41,000",
                "\u{fffd}0:00:40,000 --> 00:00:41,000",
                ":00:40,000 --> 00:00:41,000",
            ] {
                let mut text = String::new();
                for cue in 0..100 {
                    let times = format!("00:00:{cue},000 --> 00:01:{cue},000");
                    let times = if cue == 40 { damage } else { &times };
                    if let Some(number) = number_of(cue) {
                        text += &format!("{number}{between}");
                    }
                    text += &format!("{times}{between}line {cue}\n\n");
                }
                let what = format!("{name}, {between:?}, {damage}");
                let subtitles = read_srt(&text).unwrap();
                assert_eq!(subtitles.left_out, 1, "{what}");
                let words: Vec<_> = subtitles
                    .track
                    .cues
                    .iter()
                    .map(|cue| cue.text.words())
                    .collect();
                let wanted: Vec<_> = (0..100)
                    .filter(|cue| *cue != 40)
                    .map(|cue| format!("line {cue}"))
                    .collect();
                assert_eq!(words, wanted, "{what}");
            }
        }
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

/// Any one sign of the times is replaced, with numbers in the file and without.
#[test]
fn a_damaged_byte_anywhere_in_the_times() {
    let others: Vec<String> = (0..10)
        .filter(|cue| *cue != 4)
        .map(|cue| format!("{cue}0000-{cue}1000 line {cue}").replace("00000-0", "0-"))
        .collect();
    let damaged = "00:00:40,000 --> 00:00:41,000";
    for has_numbers in [true, false] {
        for at in 0..damaged.len() {
            for damage in ["\u{fffd}", "", "x", " ", "-", ">", ":", "0", ".", "<"] {
                let mut text = String::new();
                for cue in 0..10 {
                    if has_numbers {
                        text += &format!("{}\n", cue + 1);
                    }
                    let mut times = format!("00:00:{cue}0,000 --> 00:00:{cue}1,000");
                    if cue == 4 {
                        times.replace_range(at..=at, damage);
                    }
                    text += &format!("{times}\nline {cue}\n\n");
                }
                let what = format!("{has_numbers}, {at}, {damage:?}");
                let subtitles = read_srt(&text).unwrap();
                let mut cues = support::show(&subtitles.track);
                assert_eq!(cues.len() + subtitles.left_out, 10, "{what}");
                cues.retain(|cue| !cue.ends_with(" line 4"));
                assert_eq!(cues, others, "{what}");
            }
        }
    }
}

/// The same for a whole cue: its number, its times and its words.
#[test]
fn a_damaged_byte_anywhere_in_a_cue() {
    const DAMAGED: usize = 4;
    // What stands between the number and the times, and what the first is.
    for (between, first) in [
        ("\n", Some(1)),
        ("\n", Some(38)),
        ("\n", Some(95)),
        ("\n\n", Some(1)),
        ("\n\n", Some(38)),
        ("\n\n", Some(95)),
        ("\n", None),
    ] {
        let written: Vec<String> = (0..10)
            .map(|cue| {
                let number = first.map(|first| format!("{}{between}", first + cue));
                let number = number.unwrap_or_default();
                format!("{number}00:00:{cue}0,000 --> 00:00:{cue}1,000{between}line {cue}\n\n")
            })
            .collect();
        let whole = read_srt(&written.concat()).unwrap();
        assert_eq!((whole.track.cues.len(), whole.left_out), (10, 0));
        let mut others = whole.track.cues;
        others.remove(DAMAGED);

        let cue = &written[DAMAGED];
        for at in 0..cue.trim_end().len() {
            for damage in [
                "\u{fffd}", "", "x", " ", "-", ">", ":", "0", ".", ",", "<", "&", "{", "?",
            ] {
                let mut written = written.clone();
                written[DAMAGED].replace_range(at..=at, damage);
                let what = &written[DAMAGED];
                let mut damaged = read_srt(&written.concat()).unwrap();
                let count = damaged.track.cues.len();
                assert_eq!(count + damaged.left_out, 10, "{what}");
                damaged.track.cues.retain(|cue| others.contains(cue));
                assert_eq!(damaged.track.cues, others, "{what}");
            }
        }
    }
}

/// A short line in the place of a number is one only where it can be.
#[test]
fn words_that_are_like_a_damaged_number() {
    let file = |words: &str, number: &str| {
        format!(
            "8\n00:00:01,000 --> 00:00:02,000\n{words}\n{number}\n\
             00:00:03,000 --> 00:00:04,000\nc\n"
        )
    };
    for (words, number, cue) in [
        ("a\n", "\u{fffd}", "1000-2000 a"),
        ("a\n", "No", "1000-2000 a/No"),
        ("a\n", "10%", "1000-2000 a/10%"),
        ("a\n\nI\n", "9", "1000-2000 a/I"),
        // No empty line is in front of it.
        ("a", "I", "1000-2000 a/I"),
    ] {
        let text = file(words, number);
        check(&[(number, &text, &[cue, "3000-4000 c"], 0)], read_srt);
    }
}

/// The end of the line is damaged, so the words are where a place would be.
#[test]
fn a_cue_without_its_words_is_counted() {
    for (cue, left_out) in [
        ("00:00:01,000 --> 00:00:02,000 line 40", 1),
        ("00:00:01,000 --> 00:00:02,000\tline 40\n", 1),
        ("00:00:01,000 --> 00:00:02,000x", 1),
        ("00:00:01,000 --> 00:00:02,000 X1:100 Y1:20 ", 0),
        ("00:00:01,000 --> 00:00:02,000", 0),
    ] {
        let file = format!("1\n{cue}\n\n2\n00:00:03,000 --> 00:00:04,000\na\n");
        check(&[(cue, &file, &["3000-4000 a"], left_out)], read_srt);
    }
}

/// What the README says is not undone, so that it stays true.
#[test]
fn damage_that_is_not_undone() {
    check(
        &[
            (
                "a line break in the arrow, without numbers",
                "00:00:01,000 --> 00:00:02,000\na\n\n00:00:03,000 --\n 00:00:04,000\nb\n\n\
                 00:00:05,000 --> 00:00:06,000\nc\n",
                &["1000-2000 a/00:00:03,000 --/00:00:04,000/b", "5000-6000 c"],
                0,
            ),
            (
                "the same, with numbers that do not count on",
                "100\n00:00:01,000 --> 00:00:02,000\na\n\n113\n00:00:03,000 --\n 00:00:04,000\nb\n\n\
                 126\n00:00:05,000 --> 00:00:06,000\nc\n",
                &[
                    "1000-2000 a/113/00:00:03,000 --/00:00:04,000/b",
                    "5000-6000 c",
                ],
                0,
            ),
            (
                "the same, in a first cue whose number is not 1",
                "7\n00:00:01,000 --\n 00:00:02,000\na\n\n8\n00:00:03,000 --> 00:00:04,000\nb\n",
                &["3000-4000 b"],
                0,
            ),
            (
                "a line break in front of the arrow, with numbers that do not count on",
                "100\n00:00:01,000 --> 00:00:02,000\na\n\n113\n00:00:03,000\n --> 00:00:04,000\nb\n",
                &["1000-2000 a/113/00:00:03,000"],
                1,
            ),
            (
                "a number that is damaged, without an empty line in front of it",
                "1\n00:00:01,000 --> 00:00:02,000\na\n\u{fffd}\n\
                 00:00:03,000 --> 00:00:04,000\nb\n",
                &["1000-2000 a/\u{fffd}", "3000-4000 b"],
                0,
            ),
            (
                "a line break in a number",
                "11\n00:00:01,000 --> 00:00:02,000\na\n\n1\n2\n\
                 00:00:03,000 --> 00:00:04,000\nb\n",
                &["1000-2000 a/1", "3000-4000 b"],
                0,
            ),
        ],
        read_srt,
    );
}
