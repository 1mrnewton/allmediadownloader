//! What servers call their files, in every form that is met.

use allmedia_net::{disposition_names, is_attachment};

/// The name to use: the better one of those in the header.
fn name(header: impl AsRef<[u8]>) -> Option<String> {
    disposition_names(header.as_ref()).into_iter().next()
}

#[test]
fn plain_names() {
    for (header, wanted) in [
        ("attachment; filename=\"spam.txt\"", Some("spam.txt")),
        ("attachment; filename=plain.bin", Some("plain.bin")),
        ("attachment; filename=two words.bin", Some("two words.bin")),
        ("attachment; FileName=a.zip; x=y", Some("a.zip")),
        ("attachment;filename = \"a.zip\" ;size=3", Some("a.zip")),
        ("attachment filename=\"a = b.zip\"", Some("a = b.zip")),
        ("filename=a.zip", Some("a.zip")),
        // A semicolon in quotes is part of the name, and so is an escaped
        // quote.
        ("attachment; filename=\"a; b.zip\"", Some("a; b.zip")),
        (
            r#"attachment; filename="a; \"b\"; c.zip"; size=3"#,
            Some(r#"a; "b"; c.zip"#),
        ),
        // The quotes don't close.
        ("attachment; filename=\"a b.zip", Some("a b.zip")),
        // Nothing that is a name.
        ("attachment; filename=\"\"", None),
        ("attachment; filename=\" . .. \"", None),
        ("attachment; name=\"a.zip\"", None),
        ("attachment", None),
        ("inline", None),
        ("", None),
    ] {
        assert_eq!(name(header).as_deref(), wanted, "{header}");
    }
}

/// The name that is read from a plain `filename` of this value, in quotes and
/// without them.
#[track_caller]
fn assert_plain(value: &str, wanted: &str) {
    for header in [
        format!("attachment; filename=\"{value}\"; size=3"),
        format!("attachment; filename={value}"),
    ] {
        assert_eq!(name(&header).as_deref(), Some(wanted), "{header}");
    }
}

#[test]
fn plain_names_encoded_like_a_link() {
    for (value, wanted) in [
        ("encoded%20name%20(1).zip", "encoded name (1).zip"),
        ("%E6%97%A5%e6%9c%ac.zip", "日本.zip"),
        ("na%C3%AFve + more.zip", "naïve + more.zip"),
        ("100%25.zip", "100%.zip"),
        ("a%3Bb%22c.zip", "a;b\"c.zip"),
        // Undone once.
        ("a%2520b.zip", "a%20b.zip"),
        // Text, whatever it looks like. Whoever saves the file sees to that.
        ("..%2F..%2Fx", "../../x"),
        ("%2e%2e%5Cx", "..\\x"),
    ] {
        assert_plain(value, wanted);
    }
}

#[test]
fn plain_names_encoded_like_a_mail_header() {
    for (value, wanted) in [
        ("=?UTF-8?B?w6l0w6kuemlw?=", "été.zip"),
        ("=?utf-8?b?w6l0w6kuemlw?=", "été.zip"),
        ("=?UTF-8?Q?=C3=A9t=c3=a9_=231.zip?=", "été #1.zip"),
        ("=?utf-8?q?plain.zip?=", "plain.zip"),
        ("=?ISO-8859-1?Q?na=EFve.zip?=", "naïve.zip"),
        ("=?iso-8859-1?B?bmHvdmUuemlw?=", "naïve.zip"),
        ("=?UTF-8*fr?Q?=C3=A9.zip?=", "é.zip"),
        ("=?GB2312?B?1tDOxC56aXA=?=", "中文.zip"),
        // With its padding and without.
        ("=?UTF-8?B?YS56aXA=?=", "a.zip"),
        ("=?UTF-8?B?YS56aXA?=", "a.zip"),
        ("=?UTF-8?B?YWIuemlwLg==?=", "ab.zip."),
        ("=?UTF-8?B?YWIuemlwLg?=", "ab.zip."),
        // A long name is several words. The space between them is not in it,
        // and a character can be in two of them.
        ("=?UTF-8?Q?one_?= =?UTF-8?Q?two.zip?=", "one two.zip"),
        ("=?UTF-8?B?w6k=?=  =?UTF-8?B?LnppcA==?=", "é.zip"),
        ("=?UTF-8?Q?=E6=97?= =?UTF-8?B?pS56aXA=?=", "日.zip"),
        ("=?UTF-8?Q?=C3=A9?= =?ISO-8859-1?Q?=E9.zip?=", "éé.zip"),
        // Text around a word stays, with its spaces.
        ("=?UTF-8?B?w6l0w6k=?=.zip", "été.zip"),
        (
            "An =?UTF-8?Q?=C3=A9t=C3=A9?= in 100%25.zip",
            "An été in 100%25.zip",
        ),
        ("=?or not?.zip =?UTF-8?Q?=C3=A9?=", "=?or not?.zip é"),
        // Text, whatever it looks like.
        ("=?UTF-8?B?Li4vLi4veA==?=", "../../x"),
        ("=?UTF-8?Q?..=2F..=2Fx?=", "../../x"),
        ("=?UTF-8?Q?a%20b.zip?=", "a%20b.zip"),
    ] {
        assert_plain(value, wanted);
    }
}

#[test]
fn a_broken_encoding_stays_as_it_is() {
    for value in [
        // Percent signs that are text, alone or among escapes.
        "100%.zip",
        "100%",
        "50% off.zip",
        "50%zz.zip",
        "100%+5off.zip",
        "a%20b%2.zip",
        "a%20b 100%.zip",
        // Not UTF-8.
        "na%EFve.zip",
        "%E6%97.zip",
        // No end, no known kind, no known charset.
        "=?UTF-8?B?w6l0w6kuemlw",
        "=?UTF-8?B?w6l0w6kuemlw?",
        "=?UTF-8?X?w6l0w6kuemlw?=",
        "=?UTF-8?=",
        "=?x-unheard-of?Q?a.zip?=",
        "=??Q?a.zip?=",
        // Not base64, not an escape, not the charset it says.
        "=?UTF-8?B?w6l0w!?=",
        "=?UTF-8?B?w6l0w?=",
        "=?UTF-8?B?w6=l0w6k?=",
        "=?UTF-8?Q?=C3=ZZ.zip?=",
        "=?UTF-8?Q?a.zip=?=",
        "=?UTF-8?Q?na=EFve.zip?=",
        "=?UTF-8?Q?日.zip?=",
        // One word that can't be read, one that can.
        "=?UTF-8?Q?=C3=A9?= =?UTF-8?Q?=C3?=",
    ] {
        assert_plain(value, value);
    }
}

#[test]
fn no_header_is_too_odd() {
    // Everything that means something here, in every order.
    let tokens = [
        "filename", "*", "=", "\"", "\\", ";", " ", "'", "=?", "?=", "UTF-8", "?Q?", "?B?", "%",
        "C3", "é",
    ];
    let mut header = String::new();
    for number in 0..tokens.len().pow(4) {
        header.clear();
        header.push_str("attachment; filename=");
        let mut rest = number;
        for _ in 0..4 {
            header.push_str(tokens[rest % tokens.len()]);
            rest /= tokens.len();
        }
        for found in disposition_names(header.as_bytes()) {
            assert!(!found.trim().is_empty(), "{header}");
        }
    }
    // One full of beginnings costs no more than its length.
    let beginnings = format!("filename=\"{}\"", "=?a?B? ".repeat(100_000));
    assert_eq!(name(&beginnings).map(|n| n.len()), Some(700_000));
}

#[test]
fn names_that_say_their_charset() {
    for (value, wanted) in [
        ("UTF-8''%E2%82%AC%20rates.mp4", "€ rates.mp4"),
        ("utf-8'en'na%C3%AFve%27s+1.zip", "naïve's+1.zip"),
        ("ISO-8859-1''na%EFve.zip", "naïve.zip"),
        ("iso-8859-1'en'%93Hi%94%20%A3.zip", "“Hi” £.zip"),
        ("Shift_JIS'ja'%93%FA%96%7B.zip", "日本.zip"),
        ("GB2312''%D6%D0%CE%C4.zip", "中文.zip"),
        ("\"UTF-8''a%20b.deb\"", "a b.deb"),
    ] {
        // The better name, wherever it stands.
        for header in [
            format!("attachment; filename*={value}"),
            format!("attachment; filename=plain.zip; filename*={value}"),
            format!("attachment;FILENAME*={value};filename=\"plain.zip\""),
        ] {
            assert_eq!(name(&header).as_deref(), Some(wanted), "{header}");
        }
        let both = format!("attachment; filename=plain.zip; filename*={value}");
        assert_eq!(disposition_names(both.as_bytes()), [wanted, "plain.zip"]);
    }
}

#[test]
fn a_name_that_cannot_be_read_does_not_cost_the_plain_one() {
    for value in [
        "x-unheard-of''%93%FA.zip",
        "''na%C3%AFve.zip",
        "UTF-8'na%C3%AFve.zip",
        "UTF-8''na%EFve.zip",
        "Shift_JIS''%93.zip%93",
        "UTF-8''",
        "UTF-8''..",
        "naive.zip",
    ] {
        let header = format!("attachment; filename*={value}; filename=\"plain.zip\"");
        assert_eq!(name(&header).as_deref(), Some("plain.zip"), "{header}");
        let header = format!("attachment; filename*={value}");
        assert_eq!(name(&header), None, "{header}");
    }
}

#[test]
fn raw_bytes() {
    let utf8 = "attachment; filename=\"naïve 日本.zip\"";
    assert_eq!(name(utf8).as_deref(), Some("naïve 日本.zip"));
    let latin1 = b"attachment; filename=\"na\xEFve \xA9.zip\"";
    assert_eq!(name(latin1).as_deref(), Some("naïve ©.zip"));
    // What Windows servers call by that name has a few signs more.
    let windows = b"attachment; filename=\"It\x92s 5 \x80.zip\"";
    assert_eq!(name(windows).as_deref(), Some("It’s 5 €.zip"));
    // They don't cost the name that says its charset.
    let both = b"attachment; filename=\"\xDCbung.pdf\"; filename*=UTF-8''%C3%9Cbung.pdf";
    assert_eq!(disposition_names(both), ["Übung.pdf", "Übung.pdf"]);
}

#[test]
fn dispositions_that_say_save_me() {
    for (header, attachment) in [
        ("attachment", true),
        ("attachment; filename=\"report.html\"", true),
        ("  ATTACHMENT ;filename=report.html", true),
        ("Attachment\t; filename*=UTF-8''r%C3%A9sum%C3%A9.html", true),
        ("attachment filename=report.html", true),
        ("inline", false),
        ("inline; filename=\"attachment\"", false),
        ("inline; filename=\"a; attachment\"", false),
        ("filename=\"attachment\"", false),
        ("attachments", false),
        ("form-data; name=attachment", false),
        ("; attachment", false),
        ("", false),
    ] {
        assert_eq!(is_attachment(header.as_bytes()), attachment, "{header:?}");
    }
    // A name that isn't ASCII must not hide the type.
    assert!(is_attachment(b"attachment; filename=\"r\xe9sum\xe9.html\""));
}
