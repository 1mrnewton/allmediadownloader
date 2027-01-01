//! Texts from outside, and what each asks for.

use super::*;

const MAGNET: &str = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=A+B";

fn add(text: &str) -> Wish {
    Wish::Add(text.to_owned())
}

fn offer(link: &str) -> Wish {
    Wish::Offer(link.to_owned())
}

fn nothing(text: &str) -> Wish {
    Wish::Nothing(text.to_owned())
}

/// As a web page writes it into a link: `encodeURIComponent`.
fn encoded(link: &str) -> String {
    let encode = |byte: u8| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => char::from(byte).to_string(),
        b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
            char::from(byte).to_string()
        }
        _ => format!("%{byte:02X}"),
    };
    link.bytes().map(encode).collect()
}

fn own(link: &str) -> String {
    format!("allmedia:add?url={}", encoded(link))
}

#[test]
fn a_text_from_outside_asks_for_one_thing() {
    let upper = MAGNET.replace("magnet:", "MAGNET:");
    let web = "https://a.example/f.zip?a=1&b=%20+#c";
    for (text, wanted) in [
        (MAGNET, add(MAGNET)),
        (&upper, add(&upper)),
        (web, add(web)),
        (" HTTP://a.example/f \n", add("HTTP://a.example/f")),
        // The core says what is wrong with it.
        ("https://", add("https://")),
        ("allmedia:", Wish::Show),
        ("AllMedia:", Wish::Show),
        ("allmedia://", Wish::Show),
        ("allmedia:#top", Wish::Show),
        ("ftp://a.example/f", nothing("ftp://a.example/f")),
        ("javascript:alert(1)", nothing("javascript:alert(1)")),
        ("a.example/f.zip", nothing("a.example/f.zip")),
        // The running app does not know where it was.
        ("b.torrent", nothing("b.torrent")),
        ("", nothing("")),
    ] {
        assert_eq!(read(text), wanted, "{text}");
    }
}

#[test]
fn an_own_link_only_offers_one_link() {
    let web = "https://a.example/f.zip?a=1&b=%20+#c";
    let own_web = own(web);
    for (text, wanted) in [
        (own_web.as_str(), offer(web)),
        (&own(MAGNET), offer(MAGNET)),
        (&own_web.replace("allmedia", "ALLMEDIA"), offer(web)),
        (&own_web.replace(":add", "://add/"), offer(web)),
        // Written without the code, as far as that goes.
        (
            "allmedia:add?url=http://a.example/b+c",
            offer("http://a.example/b+c"),
        ),
        // The field would take it for two.
        (&own("magnet:?xt=1&dn=A B"), offer("magnet:?xt=1&dn=A%20B")),
        // Nothing but the link counts, and nothing of ours is in the way of a
        // later version.
        (
            &format!(
                "allmedia:add?name=..%2Fevil&folder=%2F&{}&header=Cookie%3A1&x",
                &own_web[13..]
            ),
            offer(web),
        ),
    ] {
        assert_eq!(read(text), wanted, "{text}");
    }
    let bad = |text: &str| assert_eq!(read(text), nothing(text), "{text}");
    for text in [
        "allmedia:add",
        "allmedia:add?",
        "allmedia:add?URL=https%3A%2F%2Fa.example",
        "allmedia:?url=https%3A%2F%2Fa.example",
        "allmedia:remove?id=1",
        "allmedia:remove?url=https%3A%2F%2Fa.example",
        "allmedia:remove",
        "allmedia:add/now?url=https%3A%2F%2Fa.example",
        "allmedia:https://a.example/f.zip",
        // No text at all.
        "allmedia:add?url=https%3A%2F%2Fa.example%2F%FF",
    ] {
        bad(text);
    }
    bad(&format!("{own_web}&url=https%3A%2F%2Fb.example"));
    // The words are about what is in there.
    for link in [
        "",
        "javascript:alert(1)",
        "ftp://a.example/f",
        "file:///etc/hosts",
        "/home/a/b.torrent",
        "https://",
        "a.example",
        "https://a.example/\nhttps://b.example/",
        "https://a.example/\u{202E}piz.f",
        "https://a.example/\0",
        // One of ours again.
        "allmedia:add?url=https%3A%2F%2Fa.example",
    ] {
        assert_eq!(read(&own(link)), nothing(link), "{link:?}");
    }
}

#[test]
fn an_offered_link_is_not_longer_than_one_of_another_process() {
    let link = |len: usize| format!("{:a<len$}", "https://a.example/");
    let longest = link(MAX_URL);
    assert_eq!(read(&own(&longest)), offer(&longest));
    let too_long = link(MAX_URL + 1);
    assert_eq!(read(&own(&too_long)), nothing(&too_long));
}

/// macOS hands over every file as a link, and Linux does so for `%U`.
#[cfg(unix)]
#[test]
fn a_torrent_file_is_found_by_its_path_and_by_its_link() {
    for (text, file) in [
        ("/home/a/My  file.torrent", "/home/a/My  file.torrent"),
        ("/home/a/b.TORRENT", "/home/a/b.TORRENT"),
        (
            "file:///home/a/My%20file.torrent",
            "/home/a/My file.torrent",
        ),
        ("FILE:///home/a/b.torrent", "/home/a/b.torrent"),
        ("file://localhost/home/a/b.torrent", "/home/a/b.torrent"),
        ("file:/home/a/b.torrent", "/home/a/b.torrent"),
        (
            "file:///home/a/%C3%A9%23%3F%25.torrent",
            "/home/a/é#?%.torrent",
        ),
    ] {
        assert_eq!(read(text), add(file), "{text}");
    }
    for text in [
        "/home/a/b.zip",
        "file:///home/a/b.zip",
        "file:///home/a/b.zip#c.torrent",
        "file:///home/a/",
        // A file on another computer.
        "file://a.example/share/b.torrent",
        "file:",
    ] {
        assert_eq!(read(text), nothing(text), "{text}");
    }
}

#[cfg(windows)]
#[test]
fn a_torrent_file_is_found_by_its_path_and_by_its_link() {
    for (text, file) in [
        (r"C:\a\My file.torrent", r"C:\a\My file.torrent"),
        ("file:///C:/a/My%20file.torrent", r"C:\a\My file.torrent"),
    ] {
        assert_eq!(read(text), add(file), "{text}");
    }
    for text in [r"C:\a\b.zip", "file://a.example/share/b.torrent"] {
        assert_eq!(read(text), nothing(text), "{text}");
    }
}

/// What Windows makes of `allmedia:add" "https://a.example/f.exe`, and of the
/// same with a magnet link.
#[test]
fn nothing_gets_in_behind_an_own_link() {
    let web = "https://a.example/f.exe";
    let alone = |args: &[&str]| alone_if_own(args.iter().map(ToString::to_string).collect());
    let offering = own(web);
    for own in ["allmedia:add", "ALLMEDIA:", "allmedia:remove?1", &offering] {
        assert_eq!(alone(&[own, web, MAGNET]), [own]);
        assert_eq!(alone(&[web, own, "allmedia:"]), [own]);
    }
    let share = r"\\host\share\a.torrent";
    for (args, kept) in [
        (&[MAGNET, share, web] as &[&str], &[MAGNET] as &[&str]),
        (
            &[MAGNET, web, "MAGNET:?xt=2", share],
            &[MAGNET, "MAGNET:?xt=2"],
        ),
        // Windows starts the app for every link with this scheme.
        (&["Magnet:", share], &["Magnet:"]),
        (&[MAGNET, "allmedia:add"], &["allmedia:add"]),
        // Not from a link: a page has no say in what comes first.
        (&[web, MAGNET, share], &[web, MAGNET, share]),
        (&[], &[]),
    ] {
        assert_eq!(alone(args), kept, "{args:?}");
    }
}

#[test]
fn only_the_path_of_a_torrent_gets_its_folder() {
    let here = std::env::current_dir().unwrap();
    let from = |arg: &str| from_anywhere(arg.to_owned());
    let expected = here.join("b c.torrent").to_string_lossy().into_owned();
    assert_eq!(from("b c.torrent"), expected);
    let own = own("https://a.example/b.torrent");
    for arg in [
        "https://a.example/b.torrent",
        "Magnet:?dn=b.torrent",
        "file:///home/a/b.torrent",
        "file:/home/a/b.torrent",
        "File:/home/a/b.torrent",
        &own,
        "a.zip",
    ] {
        assert_eq!(from(arg), arg);
    }
}
