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
