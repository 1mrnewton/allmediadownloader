//! The link on the command line.

use std::path::Path;

use allmedia_core::Url;
use allmedia_log::bare_link;
use allmedia_torrent::Magnet;

use crate::{Result, stop::Stop, torrent::OnDisk};

/// What a command is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// A link to a page, a file or a torrent file.
    Link(Url),
    Magnet(Box<Magnet>),
    /// A torrent file on the disk.
    File(OnDisk),
}

impl Source {
    /// Stands for it in the name of the record of a download.
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Link(url) => url.as_str().to_owned(),
            Self::Magnet(magnet) => magnet.to_string(),
            Self::File(file) => file.key(),
        }
    }

    /// Without what must not be in the log. A magnet link is a query from its
    /// start to its end.
    pub(crate) fn in_the_log(&self) -> String {
        match self {
            Self::Link(url) => bare_link(url.as_str()),
            Self::Magnet(_) => "magnet:".to_owned(),
            Self::File(_) => "a torrent file".to_owned(),
        }
    }
}

/// What the user typed behind `amd <command>`: a link that [`parse`] takes, a
/// magnet link, or the path of a torrent file.
pub(crate) fn source(text: &str, command: &str, has_options: bool) -> Result<Source> {
    let start = text.trim().get(.."magnet:".len());
    if start.is_some_and(|start| start.eq_ignore_ascii_case("magnet:")) {
        // The words repeat nothing of the link.
        let magnet = Magnet::parse(text).map_err(|e| Stop::usage(e.to_string()))?;
        return Ok(Source::Magnet(Box::new(magnet)));
    }
    if is_torrent_file(text) {
        return OnDisk::read(Path::new(text)).map(Source::File);
    }
    parse(text, command, has_options).map(Source::Link)
}

/// Whether this is meant as the path of a torrent file. One that isn't there
/// is still no `example.com/a.torrent`, and is named only if it can hold no
/// login.
fn is_torrent_file(text: &str) -> bool {
    let end = text.len().checked_sub(".torrent".len());
    let end = end.and_then(|at| text.get(at..));
    if text.contains("://") || !end.is_some_and(|end| end.eq_ignore_ascii_case(".torrent")) {
        return false;
    }
    let is_link = text.contains('/') && without_scheme(text).is_some();
    Path::new(text).exists() || !is_link && !text.contains(['@', '?'])
}

/// The link the user typed behind `amd <command>`, if this tool can open it.
/// `has_options` says whether there was more: a header is not repeated, and a
/// command without the options would do something else.
///
/// What it says about another is on the screen and in the log, so it repeats
/// no login and no query. Nor does it repeat a text that is no link: that can
/// be the rest of a header without quotes.
pub(crate) fn parse(text: &str, command: &str, has_options: bool) -> Result<Url> {
    let text = text.trim();
    let parsed = match Url::parse(text) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => return Ok(url),
        other => other,
    };
    if let Some(link) = without_scheme(text) {
        let link = shown(&link);
        let next = if has_options {
            format!("Try the same command with {link}")
        } else {
            format!("Try: amd {command} {link}")
        };
        return Err(Stop::usage("`https://` is missing in front of the link").with_next(next));
    }
    match parsed {
        // In `name:password@host` the scheme is the name.
        Ok(url) if !text.contains('@') && !text.contains("%40") => Err(Stop::usage(format!(
            "only http, https and magnet links are supported, not {}",
            url.scheme()
        ))),
        Ok(_) => Err(Stop::usage(
            "only http, https and magnet links are supported",
        )),
        // The words name the part that is wrong, and never what is in it.
        Err(e) if text.contains("://") => {
            let why = match e.to_string() {
                _ if server(text).contains(char::is_whitespace) => {
                    "there is a space in the name of the server".to_owned()
                }
                why if why.contains("domain") => "the name of the server isn't valid".to_owned(),
                why => why,
            };
            Err(Stop::usage(format!("the link can't be used: {why}")))
        }
        Err(_) => Err(Stop::usage(
            "this is no link; one starts with https:// or http://",
        )),
    }
}

/// What stands where the server's name and port belong in a text that has a
/// `://` and is still no link.
fn server(text: &str) -> &str {
    let rest = text.split_once("://").map_or("", |(_, rest)| rest);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let login = rest[..end].rfind('@').map_or(0, |at| at + 1);
    &rest[login..end]
}

/// The link that `text` is with `https://` in front, if what it starts with
/// looks like the name of a server: `www.example.com/a.zip`,
/// `example.com:8080/a.zip`, `127.0.0.1/a.zip`.
fn without_scheme(text: &str) -> Option<Url> {
    if text.contains("://") {
        return None;
    }
    let link = Url::parse(&format!("https://{text}")).ok()?;
    let host = link.host_str()?;
    let is_name = host == "localhost" || host.starts_with('[') || {
        let mut labels = host.split('.');
        labels.clone().count() > 1 && labels.all(|label| !label.is_empty())
    };
    is_name.then_some(link)
}

/// The link as the user can type it, with an ellipsis for what must not be
/// repeated.
fn shown(link: &Url) -> String {
    let bare = bare_link(link.as_str());
    let has_login = !link.username().is_empty() || link.password().is_some();
    if has_login || bare.contains('…') {
        return "https://…".to_owned();
    }
    let is_cut = bare.len() < link.as_str().len();
    let bare = if is_cut { bare + "…" } else { bare };
    // A `Url` leaves more than this as it is, and to some shell each of the
    // others means something: `[1]` is a pattern to zsh.
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-._/:%+,=@…".contains(c);
    if bare.chars().all(is_plain) {
        bare
    } else {
        format!("'{}'", bare.replace('\'', "%27"))
    }
}

/// The link without the name and password that may be in it, to print it.
/// The user's own can be in every link of a page: relative ones take it over.
pub(crate) fn without_login(link: &Url) -> Url {
    let mut link = link.clone();
    // Only a link without a host refuses this, and that one has no login.
    let _ = link.set_username("");
    let _ = link.set_password(None);
    link
}

/// A link that a site gave for what is behind `given`, to print it. It can
/// have a key in it that lets anybody in for an hour or so, under any name,
/// and what this tool prints ends up in bug reports. So all of the query is
/// left out, unless the user has typed each part of it or it is known to be
/// harmless.
pub(crate) fn of_site(link: &Url, given: &Url) -> String {
    let mut link = without_login(link);
    let is_typed = |pair| given.query_pairs().any(|typed| typed == pair);
    let mut pairs = link.query_pairs();
    if !pairs.all(|(name, value)| is_harmless(&name, &value) || is_typed((name, value))) {
        link.set_query(None);
        link.set_fragment(None);
        return format!("{link}?…");
    }
    let is_shown = |part: &str| given.fragment() == Some(part) || is_anchor(part);
    if link.fragment().is_none_or(is_shown) {
        return link.into();
    }
    link.set_fragment(None);
    format!("{link}#…")
}

/// Whether this part of a query says only which thing is meant, or how it is
/// to be shown. An id is no key, and shorter than most.
fn is_harmless(name: &str, value: &str) -> bool {
    const NAMES: [&str; 17] = [
        "v", "id", "list", "index", "item", "page", "p", "lang", "hl", "format", "quality",
        "width", "height", "w", "h", "dl", "download",
    ];
    NAMES.contains(&name) && value.len() <= 64
}

/// Whether what stands behind the `#` is a place on the page.
fn is_anchor(part: &str) -> bool {
    part.len() <= 16 && (part.chars()).all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_in_the_link_of_a_site_is_not_printed() {
        let given = Url::parse("https://x.test/s/1?id=7&authkey=mine").unwrap();
        for (link, printed) in [
            ("https://x.test/a.zip", "https://x.test/a.zip"),
            (
                "https://x.test/w?v=1&list=2#t",
                "https://x.test/w?v=1&list=2#t",
            ),
            // The user has it already.
            (
                "https://bob:hunter2@x.test/s/1?authkey=mine&page=2",
                "https://x.test/s/1?authkey=mine&page=2",
            ),
            ("https://x.test/s/1?authkey=other", "https://x.test/s/1?…"),
            (
                "https://cdn.test/a.zip?id=7&tempauth=v1.tok3n#x",
                "https://cdn.test/a.zip?…",
            ),
            (
                "https://cdn.test/a.zip?X-Amz-Date=1&X-Amz-Signature=tok3n",
                "https://cdn.test/a.zip?…",
            ),
            (
                "https://cdn.test/a.zip?key=tok3n",
                "https://cdn.test/a.zip?…",
            ),
            // What the user has typed doesn't make the rest known.
            (
                "https://x.test/s/1?authkey=mine&ticket=tok3n",
                "https://x.test/s/1?…",
            ),
            // The keys of some have a place behind the `#`.
            (
                "https://x.test/f/7#access_token=tok3n",
                "https://x.test/f/7#…",
            ),
            (
                "https://x.test/f/7#tok3ntok3ntok3ntok3ntok3n",
                "https://x.test/f/7#…",
            ),
        ] {
            assert_eq!(of_site(&Url::parse(link).unwrap(), &given), printed);
        }
        // Nobody can have a list of all names.
        for query in [
            "api_key=tok3n",
            "apikey=tok3n",
            "access_key=tok3n",
            "session=tok3n",
            "pass=tok3n",
            "hdnts=exp=1~hmac=tok3n",
            "e=1&st=tok3n",
            "tok3n",
            &format!("id={}", "tok3n".repeat(20)),
        ] {
            let link = Url::parse(&format!("https://cdn.test/a.zip?{query}")).unwrap();
            assert_eq!(
                of_site(&link, &given),
                "https://cdn.test/a.zip?…",
                "{query}"
            );
        }
        // The same, typed by the user.
        let given = Url::parse("https://x.test/f/7?api_key=mine#tok3ntok3ntok3ntok3n").unwrap();
        assert_eq!(of_site(&given, &given), given.as_str());
    }

    fn refused(text: &str) -> (String, Option<String>) {
        let stop = parse(text, "get", false).unwrap_err();
        assert_eq!(stop.code(), 2, "{text}");
        let words = stop.words().unwrap();
        (words.why.clone(), words.next.clone())
    }

    #[test]
    fn a_missing_scheme_is_named_and_the_command_shown_with_it() {
        for (text, link) in [
            ("www.example.com/a.zip", "https://www.example.com/a.zip"),
            (" example.com ", "https://example.com/"),
            ("example.com:8080/a", "https://example.com:8080/a"),
            ("localhost:8080/a", "https://localhost:8080/a"),
            ("127.0.0.1:8080/a", "https://127.0.0.1:8080/a"),
            ("//cdn.example.com/a", "https://cdn.example.com/a"),
            ("x.test/a (1).zip", "'https://x.test/a%20(1).zip'"),
            ("x.test/a[1].zip", "'https://x.test/a[1].zip'"),
            ("x.test/it's", "'https://x.test/it%27s'"),
            ("x.test/a-b_c+d,e=1%20@f", "https://x.test/a-b_c+d,e=1%20@f"),
            // A query can be a token.
            ("x.test/watch?v=t0psecret", "https://x.test/watch…"),
            ("alice:hunter2@x.test/v", "https://…"),
            ("alice@x.test/v", "https://…"),
        ] {
            let (why, next) = refused(text);
            assert_eq!(why, "`https://` is missing in front of the link");
            assert_eq!(next.unwrap(), format!("Try: amd get {link}"), "{text}");
        }
    }

    #[test]
    fn a_command_with_options_is_not_shown_without_them() {
        for (text, link) in [
            ("x.test/a.zip", "https://x.test/a.zip"),
            ("x.test/a[1].zip", "'https://x.test/a[1].zip'"),
        ] {
            let stop = parse(text, "get", true).unwrap_err();
            let next = stop.words().unwrap().next.clone();
            assert_eq!(next.unwrap(), format!("Try the same command with {link}"));
        }
    }

    #[test]
    fn what_is_no_link_is_not_repeated() {
        for text in [
            "s=t0psecret",
            "t0psecret",
            "",
            "http//alice:t0psecret@h.test/v",
            "alice:t0psecret",
            "ftp:/alice:t0psecret@h.test/v",
            "http://alice:t0psecret@:x/v",
            "http://h.test:x/v?s=t0psecret",
        ] {
            let (why, next) = refused(text);
            assert!(!why.contains("t0psecret"), "{text}: {why}");
            assert_eq!(next, None, "{text}");
        }
        let (why, _) = refused("http://h.test:x/v");
        assert_eq!(why, "the link can't be used: invalid port number");
    }

    #[test]
    fn a_torrent_is_a_magnet_link_or_a_file() {
        let folder = std::env::current_exe().unwrap().with_file_name("amd-link");
        std::fs::create_dir_all(&folder).unwrap();
        let there = folder.join("There.Torrent");
        std::fs::write(&there, "no torrent").unwrap();
        for (text, code, want) in [
            // It is there, and is no torrent.
            (there.to_str().unwrap(), 1, "is no torrent file, or damaged"),
            ("a.torrent", 2, "there is no file a.torrent"),
            ("./a.torrent", 2, "there is no file ./a.torrent"),
            ("some/a.torrent", 2, "there is no file some/a.torrent"),
            ("x.test/a.torrent", 2, "`https://` is missing"),
            ("http//u:t0psecret@h/a.torrent", 2, "this is no link"),
            (
                "magnet:?dn=t0psecret",
                2,
                "the magnet link names no torrent",
            ),
            (
                "MAGNET:?xt=urn:btih:t0psecret",
                2,
                "the magnet link is damaged",
            ),
        ] {
            let stop = source(text, "get", false).unwrap_err();
            let why = &stop.words().unwrap().why;
            assert!(why.contains(want) && !why.contains("t0psecret"), "{why}");
            assert_eq!(stop.code(), code, "{why}");
        }
        std::fs::remove_dir_all(&folder).unwrap();

        const HASH: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
        let link = format!(" Magnet:?xt=urn:btih:{HASH}&tr=http://t.test/t0psecret");
        let magnet = source(&link, "get", false).unwrap();
        assert!(matches!(&magnet, Source::Magnet(m) if m.info_hash().to_string() == HASH));
        assert_eq!(magnet.in_the_log(), "magnet:");
        let web = source("https://x.test/a.torrent?key=1", "get", false).unwrap();
        assert_eq!(web.in_the_log(), "https://x.test/a.torrent");
    }

    #[test]
    fn a_server_that_cannot_be_is_named_as_what_is_wrong() {
        const SPACE: &str = "the link can't be used: there is a space in the name of the server";
        const NAME: &str = "the link can't be used: the name of the server isn't valid";
        for (text, want) in [
            ("https://exa mple.com/a.zip", SPACE),
            ("https:// example.com/a.zip", SPACE),
            ("https://u:t0p secret@exa mple.com:80?a", SPACE),
            ("https://a b", SPACE),
            // The space is somewhere else, and no fault.
            ("https://exa%mple.com/a b.zip", NAME),
            ("https://u:t0p secret@a<b.com/", NAME),
            ("https://xn--a.com/", NAME),
        ] {
            assert_eq!(refused(text), (want.to_owned(), None), "{text}");
        }
    }

    #[test]
    fn a_login_is_taken_off_and_nothing_else() {
        for (link, bare) in [
            ("https://u:p@x.test/a?b=c#d", "https://x.test/a?b=c#d"),
            ("https://u@x.test:81/@a", "https://x.test:81/@a"),
            ("https://x.test/a", "https://x.test/a"),
            ("magnet:?xt=urn:btih:abc", "magnet:?xt=urn:btih:abc"),
        ] {
            assert_eq!(without_login(&Url::parse(link).unwrap()).as_str(), bare);
        }
    }

    #[test]
    fn a_link_is_taken_as_it_is() {
        for text in ["https://u:p@x.test/a?b=c#d", "HTTP://x.test/"] {
            let link = parse(text, "info", false).unwrap();
            assert_eq!(link, Url::parse(text).unwrap());
        }
    }
}
