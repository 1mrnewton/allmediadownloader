//! What the extension and this program say to each other. The README has the
//! contract.

use std::borrow::Cow;

use allmedia_ipc::{Cookie, Extension, Header, LeftOut, Link, MAX_FILE_NAME, MAX_TITLE, Request};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::manifest::Starter;

/// The version of these messages.
const VERSION: u32 = 1;

/// The headers that a download can need. The others are about the browser's
/// own connection, and the app makes its own.
const HEADERS: [&str; 7] = [
    "Referer",
    "Origin",
    "Cookie",
    "Authorization",
    "User-Agent",
    "Accept",
    "Accept-Language",
];

/// The longest ending of a file name, in bytes. What follows the last dot of
/// a longer one is a part of a sentence.
const MAX_ENDING: usize = 32;

/// The longest text of an answer, in characters. The app keeps to it already;
/// one of another build might not, and the browser takes no long messages.
const MAX_TEXT: usize = 500;

/// A message from the extension.
#[derive(Debug)]
pub(crate) struct Incoming {
    /// `None` if the message is too broken to have one.
    pub(crate) id: Option<i64>,
    /// Who sent it, if that is known.
    pub(crate) from: Option<Extension>,
    /// What it asks for, or why it can't be understood.
    pub(crate) request: Result<Request, String>,
}

/// The parts of a message as they stand in it. Each is read on its own, so
/// that a broken one leaves the id readable.
#[derive(Deserialize)]
struct Parts<'a> {
    #[serde(borrow)]
    v: Option<&'a RawValue>,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(borrow, rename = "type")]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    from: Option<&'a RawValue>,
    #[serde(borrow)]
    links: Option<&'a RawValue>,
    #[serde(borrow)]
    site: Option<&'a RawValue>,
    #[serde(borrow)]
    cookies: Option<&'a RawValue>,
}

/// A link as the extension writes it. It has the fields of [`Link`], except
/// that any optional one may be `null`.
///
/// The two addresses have to be right. The rest only helps, so it is read on
/// its own, and what is wrong with it is no reason to lose the link.
#[derive(Deserialize)]
struct Found<'a> {
    url: String,
    #[serde(borrow)]
    kind: Option<&'a RawValue>,
    page_url: Option<String>,
    #[serde(borrow)]
    page_title: Option<&'a RawValue>,
    #[serde(borrow)]
    file_name: Option<&'a RawValue>,
    #[serde(borrow)]
    headers: Option<&'a RawValue>,
}

/// Reads a message to this program, which `starter` has started. No text that
/// comes back repeats what is in it.
pub(crate) fn read(body: &[u8], starter: Starter) -> Incoming {
    let Ok(parts) = serde_json::from_slice::<Parts>(body) else {
        return Incoming {
            id: None,
            from: None,
            request: Err("The message is not valid.".to_owned()),
        };
    };
    let from = starter.sender(parse(parts.from));
    let request = match starter {
        // The manifest lets in no other. This is for one that somebody changed.
        Starter::Stranger => Err("The message is not from the add-on of All Media Downloader."),
        Starter::Firefox | Starter::Other => request(&parts, from.as_ref()),
    };
    Incoming {
        id: parse(parts.id),
        from,
        request: request.map_err(str::to_owned),
    }
}

fn request(parts: &Parts, from: Option<&Extension>) -> Result<Request, &'static str> {
    if parse::<i64>(parts.id).is_none() {
        return Err("The message has no valid id.");
    }
    if parse(parts.v) != Some(VERSION) {
        return Err(
            "The browser extension and All Media Downloader are of versions \
             that don't fit together. Update both.",
        );
    }
    match parse::<String>(parts.kind).as_deref() {
        Some("ping") => Ok(Request::Ping),
        Some("show") => Ok(Request::Show),
        Some("add") => {
            let links: Vec<Found> = parse(parts.links).ok_or("The links are not valid.")?;
            let links = links.into_iter().map(link).collect();
            Ok(Request::Add { links })
        }
        Some("cookies") => cookies(parts, from),
        _ => Err("This kind of message is not known."),
    }
}

/// The cookies of a site. Unlike links they are taken as a whole or not at all,
/// and only if it is known which extension sent them.
fn cookies(parts: &Parts, from: Option<&Extension>) -> Result<Request, &'static str> {
    if from.is_none() {
        return Err("The message does not say which browser it comes from.");
    }
    Ok(Request::Cookies {
        site: parse(parts.site).ok_or("The site is not valid.")?,
        cookies: parse::<Vec<Cookie>>(parts.cookies).ok_or("The cookies are not valid.")?,
    })
}

/// `None` if it is missing or something else. The parser's own message is
/// dropped: it quotes what it found.
fn parse<'a, T: Deserialize<'a>>(part: Option<&'a RawValue>) -> Option<T> {
    serde_json::from_str(part?.get()).ok()
}

fn link(found: Found) -> Link {
    let mut link = Link::new(found.url);
    link.kind = parse(found.kind);
    link.page_url = found.page_url;
    link.page_title = title(found.page_title);
    link.file_name = file_name(found.file_name);
    link.headers = headers(found.headers);
    link
}

/// Those of the list that a download can need. One without a text for its
/// value is left out, whatever its name: the browser has some.
fn headers(list: Option<&RawValue>) -> Vec<Header> {
    let list: Vec<&RawValue> = parse(list).unwrap_or_default();
    list.into_iter()
        .filter_map(|header| parse::<Header>(Some(header)))
        .filter(|header| HEADERS.iter().any(|h| h.eq_ignore_ascii_case(&header.name)))
        .collect()
}

/// The title of the page. Some have a whole post in it, which is cut.
fn title(text: Option<&RawValue>) -> Option<String> {
    let mut title = repaired(text, |c| c == '\0')?;
    title.truncate(boundary(&title, MAX_TITLE));
    Some(title)
}

/// The name for the file. The app cuts it to what a disk takes; here it only
/// has to get through, with the ending that says what the file is.
fn file_name(text: Option<&RawValue>) -> Option<String> {
    let mut name = repaired(text, char::is_control)?;
    if name.len() > MAX_FILE_NAME {
        let ending = ending(&name).to_owned();
        name.truncate(boundary(&name, MAX_FILE_NAME - ending.len()));
        name.push_str(&ending);
    }
    Some(name)
}

/// The end of a file name from its last dot on, or from the one before `tar`:
/// `.zip`, `.tar.gz`. Empty if there is none.
fn ending(name: &str) -> &str {
    let Some((stem, _)) = name.rsplit_once('.') else {
        return "";
    };
    let tar = stem.len().saturating_sub(4);
    let packed = stem
        .get(tar..)
        .is_some_and(|end| end.eq_ignore_ascii_case(".tar"));
    let ending = &name[if packed { tar } else { stem.len() }..];
    if ending.len() > MAX_ENDING {
        return "";
    }
    ending
}

/// The last place between two characters that is not behind `max`.
fn boundary(text: &str, max: usize) -> usize {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// The text, with U+FFFD for each character that `bad` finds and for each half
/// of a surrogate pair. JavaScript has such halves in its strings, for example
/// where a script cut an emoji in two, and writes them as `\ud83d`. `None` if
/// it is no text.
fn repaired(text: Option<&RawValue>, bad: impl Fn(char) -> bool) -> Option<String> {
    /// As bytes, because only then are the halves let through.
    #[derive(Deserialize)]
    struct Text<'a>(#[serde(borrow)] Cow<'a, [u8]>);

    let Text(bytes) = parse(text)?;
    let mut bytes = bytes.into_owned();
    // They come out as three bytes that are not UTF-8, and U+FFFD has three
    // as well.
    for start in 0..bytes.len() {
        if let Some(half @ [0xed, 0xa0..=0xbf, _]) = bytes.get_mut(start..start + 3) {
            half.copy_from_slice("\u{fffd}".as_bytes());
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(text.replace(bad, "\u{fffd}"))
}

/// What went wrong, for the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Code {
    /// The app did not get the request.
    NotRunning,
    /// The app said no.
    Refused,
    BadRequest,
    /// The running app is of a build that this one can't talk to.
    Version,
    /// The app may or may not have taken the request.
    UnknownOutcome,
}

/// The answer to one message.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Answer {
    /// `null` for a message without a readable one.
    id: Option<i64>,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Code>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    left_out: Vec<LeftOut>,
}

impl Answer {
    pub(crate) fn taken(id: Option<i64>) -> Self {
        Self {
            id,
            ok: true,
            running: None,
            version: None,
            error: None,
            message: None,
            left_out: Vec::new(),
        }
    }

    /// The app has taken the links but for these.
    pub(crate) fn taken_without(id: Option<i64>, mut left_out: Vec<LeftOut>) -> Self {
        for link in &mut left_out {
            link.message = cut(&link.message);
        }
        Self {
            left_out,
            ..Self::taken(id)
        }
    }

    /// To a ping.
    pub(crate) fn running(id: Option<i64>, running: bool) -> Self {
        Self {
            running: Some(running),
            version: Some(env!("CARGO_PKG_VERSION")),
            ..Self::taken(id)
        }
    }

    pub(crate) fn failed(id: Option<i64>, error: Code, message: &str) -> Self {
        Self {
            ok: false,
            error: Some(error),
            message: Some(cut(message)),
            ..Self::taken(id)
        }
    }

    pub(crate) fn json(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(self)
    }
}

fn cut(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

#[cfg(test)]
mod tests {
    use allmedia_ipc::{Browser, LinkKind};

    use super::*;

    /// As from a browser made from Chromium.
    fn read(body: &[u8]) -> Incoming {
        super::read(body, Starter::Other)
    }

    fn links(message: &str) -> Vec<Link> {
        match read(message.as_bytes()).request {
            Ok(Request::Add { links }) => links,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_messages_of_the_contract_are_understood() {
        for (message, id, request) in [
            (r#"{"v":1,"id":7,"type":"ping"}"#, 7, Request::Ping),
            (r#"{"v":1,"id":8,"type":"show"}"#, 8, Request::Show),
            (
                r#"{"v":1,"id":9,"type":"add","links":[{"url":"https://a.example/f"}]}"#,
                9,
                Request::add(["https://a.example/f"]),
            ),
            // Fields of a newer extension.
            (
                r#"{"new":[{}],"type":"ping","id":-1,"v":1}"#,
                -1,
                Request::Ping,
            ),
        ] {
            let incoming = read(message.as_bytes());
            assert_eq!(incoming.id, Some(id));
            assert_eq!(incoming.request, Ok(request), "{message}");
        }
    }

    #[test]
    fn a_link_keeps_what_the_browser_knows_about_it() {
        let found = links(
            r#"{"v":1,"id":1,"type":"add","links":[
                {"url":"https://a.example/f?a=1","page_url":"https://a.example/","page_title":"A \"b\"\n\u00e9",
                 "file_name":"f.zip","headers":[{"name":"Referer","value":"https://a.example/"}],"new":1},
                {"url":"magnet:?xt=urn:btih:a","page_url":null,"page_title":null,"file_name":null,"headers":null}]}"#,
        );
        let mut first = Link::new("https://a.example/f?a=1");
        first.page_url = Some("https://a.example/".into());
        first.page_title = Some("A \"b\"\n\u{e9}".into());
        first.file_name = Some("f.zip".into());
        first.headers = vec![Header::new("Referer", "https://a.example/")];
        assert_eq!(found, [first, Link::new("magnet:?xt=urn:btih:a")]);
    }

    #[test]
    fn a_link_keeps_its_kind_if_it_is_one_that_is_known() {
        for (json, kind) in [
            (r#""caught""#, Some(LinkKind::Caught)),
            (r#""chosen""#, Some(LinkKind::Chosen)),
            (r#""download""#, Some(LinkKind::Download)),
            (r#""Caught""#, None),
            (r#""dreamt""#, None),
            (r#""\ud83d""#, None),
            ("null", None),
            ("1", None),
            (r#"["caught"]"#, None),
            (r#"{"caught":true}"#, None),
        ] {
            assert_eq!(one_link("kind", json).kind, kind, "{json}");
        }
    }

    #[test]
    fn a_message_says_which_extension_sent_it() {
        let edge = Extension::new(Browser::Edge, "0.1.0");
        let longest = "1".repeat(allmedia_ipc::MAX_VERSION);
        let long = |version: &str| format!(r#"{{"browser":"edge","version":"{version}"}}"#);
        for (from, expected) in [
            (r#"{"browser":"edge","version":"0.1.0"}"#, edge.clone()),
            (r#"{"version":"0.1.0","new":1,"browser":"edge"}"#, edge),
            (&long(&longest), Extension::new(Browser::Edge, &longest)),
            (&long(&format!("{longest}1")), None),
            (&long(&"1.".repeat(100_000)), None),
            (&long("0.1.0 s3cr3t"), None),
            (r#"{"browser":"s3cr3t","version":"1"}"#, None),
            (r#"{"browser":"edge","version":1}"#, None),
            (r#"{"browser":"edge","version":"\ud83d"}"#, None),
            (
                r#"{"browser":"edge"}"#,
                Some(Extension::without_version(Browser::Edge)),
            ),
            (r#""edge""#, None),
            // Only the arguments of this program say that.
            (r#"{"browser":"firefox","version":"0.1.0"}"#, None),
            (r#"{"browser":"firefox"}"#, None),
            ("[]", None),
            ("null", None),
            ("7", None),
        ] {
            for (body, request) in [
                (r#""type":"ping""#, Request::Ping),
                (r#""type":"show""#, Request::Show),
                (r#""type":"add","links":[{"url":"a"}]"#, Request::add(["a"])),
            ] {
                let message = format!(r#"{{"v":1,"id":5,{body},"from":{from}}}"#);
                let incoming = read(message.as_bytes());
                assert_eq!(incoming.from, expected, "{from}");
                assert!(!format!("{incoming:?}").contains("s3cr3t"));
                assert_eq!(incoming.request, Ok(request), "{from}");
            }
        }
    }

    #[test]
    fn only_headers_that_a_download_needs_go_on() {
        let names = [
            "cookie",
            "Range",
            "Host",
            "REFERER",
            "Accept-Encoding",
            "bad name",
            "Accept-Language",
            "Sec-Fetch-Mode",
        ];
        let headers: Vec<Header> = names.iter().map(|n| Header::new(*n, "x")).collect();
        let headers = serde_json::to_string(&headers).unwrap();
        let found = links(&format!(
            r#"{{"v":1,"id":1,"type":"add","links":[{{"url":"a","headers":{headers}}}]}}"#
        ));
        let kept: Vec<&str> = found[0].headers.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(kept, ["cookie", "REFERER", "Accept-Language"]);
    }

    /// The one link of a message, with this field given as JSON.
    fn one_link(field: &str, json: &str) -> Link {
        let mut found = links(&format!(
            r#"{{"v":1,"id":1,"type":"add","links":[{{"url":"https://a.example/f","{field}":{json}}}]}}"#
        ));
        assert_eq!(found.len(), 1);
        let link = found.remove(0);
        assert_eq!(link.url, "https://a.example/f");
        // The app takes it.
        let links = vec![link.clone()];
        assert_eq!(Request::Add { links }.check(), Ok(()), "{json}");
        link
    }

    /// What is sent, and what goes on as the title and as the name.
    #[test]
    fn a_title_or_a_name_that_cannot_be_read_does_not_cost_the_link() {
        for (json, title, name) in [
            // A first half: at the end, before a letter, before an escape,
            // before another half, and before a whole pair.
            (r#""cut \ud83d""#, "cut \u{fffd}", "cut \u{fffd}"),
            (r#""\uD83Dcut""#, "\u{fffd}cut", "\u{fffd}cut"),
            (r#""\ud83d\\n""#, "\u{fffd}\\n", "\u{fffd}\\n"),
            (r#""\ud83d\u0041""#, "\u{fffd}A", "\u{fffd}A"),
            (
                r#""\ud83d\ud83d\ude00""#,
                "\u{fffd}\u{1f600}",
                "\u{fffd}\u{1f600}",
            ),
            // A second half, alone and before a first one.
            (r#""\ude00cut""#, "\u{fffd}cut", "\u{fffd}cut"),
            (r#""\ude00\ud83d""#, "\u{fffd}\u{fffd}", "\u{fffd}\u{fffd}"),
            // The characters around the halves are none.
            (r#""\ud7ff\ue000""#, "\u{d7ff}\u{e000}", "\u{d7ff}\u{e000}"),
            ("\"\u{d7ff}\u{ed}\"", "\u{d7ff}\u{ed}", "\u{d7ff}\u{ed}"),
            (r#""a\u0000b""#, "a\u{fffd}b", "a\u{fffd}b"),
            // Line breaks are at home in a title and not in a name.
            (r#""a\n\tb""#, "a\n\tb", "a\u{fffd}\u{fffd}b"),
            (
                r#""\u001b[2J\u0085""#,
                "\u{1b}[2J\u{85}",
                "\u{fffd}[2J\u{fffd}",
            ),
            (r#""é \ud83d\ude00""#, "é \u{1f600}", "é \u{1f600}"),
            (r#""""#, "", ""),
        ] {
            let link = one_link("page_title", json);
            assert_eq!(link.page_title.as_deref(), Some(title), "{json}");
            let link = one_link("file_name", json);
            assert_eq!(link.file_name.as_deref(), Some(name), "{json}");
        }
        for json in ["null", "5", "true", "[]", "[104,105]", "{}", r#"["a"]"#] {
            assert_eq!(one_link("page_title", json).page_title, None, "{json}");
            assert_eq!(one_link("file_name", json).file_name, None, "{json}");
        }
    }

    /// The browser gives a header with bytes that are no text a `binaryValue`
    /// and no `value`.
    #[test]
    fn a_header_that_cannot_be_read_does_not_cost_the_link() {
        let referer = r#"{"name":"Referer","value":"https://a.example/"}"#;
        for broken in [
            r#"{"name":"X-A","binaryValue":[1]}"#,
            r#"{"name":"X-A","value":null}"#,
            r#"{"name":"X-A","value":"\ud83d"}"#,
            r#"{"name":"X-A\u0000","value":"\u0000"}"#,
            r#"{"name":"Cookie","binaryValue":[115,51,99]}"#,
            r#"{"name":"Cookie","value":null,"binaryValue":[1]}"#,
            // Repaired, it would be another cookie.
            r#"{"name":"Cookie","value":"a=\ud83d"}"#,
            r#"{"name":"Cookie","value":5}"#,
            r#"{"name":"Cookie","value":["a=1"]}"#,
            r#"{"name":"Cookie"}"#,
            r#"{"name":"Cookie\ud83d","value":"a=1"}"#,
            r#"{"name":null,"value":"a=1"}"#,
            r#"{"value":"a=1"}"#,
            "{}",
            "[]",
            "null",
            r#""Cookie: a=1""#,
        ] {
            let found = one_link("headers", &format!("[{broken},{referer},{broken}]"));
            let kept = [Header::new("Referer", "https://a.example/")];
            assert_eq!(found.headers, kept, "{broken}");
        }
        for none in ["null", "[]", "{}", "5", r#""Cookie: a=1""#] {
            assert_eq!(one_link("headers", none).headers, [], "{none}");
        }
        // More is known about it than is asked for.
        let more = r#"[{"name":"Cookie","value":"a=1","binaryValue":null,"new":[{}]}]"#;
        let kept = [Header::new("Cookie", "a=1")];
        assert_eq!(one_link("headers", more).headers, kept);
    }

    #[test]
    fn a_long_name_loses_the_end_of_its_stem_and_keeps_its_ending() {
        let long = "é".repeat(MAX_FILE_NAME);
        let cut = |name: &str| {
            let link = one_link("file_name", &serde_json::to_string(name).unwrap());
            link.file_name.unwrap()
        };
        for (ending, kept) in [
            (".zip", ".zip"),
            (".TAR.GZ", ".TAR.GZ"),
            (".user.js", ".js"),
            (".é", ".é"),
            ("", ""),
        ] {
            // An even and an odd number of bytes before the ending.
            for start in ["", "a"] {
                let name = cut(&format!("{start}{long}{ending}"));
                // As long as it can be with whole characters.
                assert!(name.len() + 1 >= MAX_FILE_NAME, "{ending}: {}", name.len());
                let stem = name.strip_suffix(kept).unwrap();
                assert_eq!(stem, &format!("{start}{long}")[..stem.len()], "{ending}");
            }
        }
        // The last dot is one of a sentence.
        let name = format!("No. 1 {long}");
        assert_eq!(cut(&name), name[..MAX_FILE_NAME]);
        let name = format!("{long}. {}", "and more ".repeat(4));
        assert_eq!(cut(&name), long[..MAX_FILE_NAME]);
        // Nothing but an ending.
        let name = format!(".{long}");
        assert_eq!(cut(&name), name[..MAX_FILE_NAME - 1]);

        // One that just fits is left as it is, and one that a repair makes too
        // long is not.
        let name = format!("{}.zip", "a".repeat(MAX_FILE_NAME - 4));
        assert_eq!(cut(&name), name);
        let name = format!("{}\n.zip", "a".repeat(MAX_FILE_NAME - 5));
        assert_eq!(cut(&name), format!("{}.zip", "a".repeat(MAX_FILE_NAME - 5)));
    }

    #[test]
    fn a_long_title_is_cut_between_characters() {
        let title = "é".repeat(MAX_TITLE);
        let found = links(&format!(
            r#"{{"v":1,"id":1,"type":"add","links":[{{"url":"a","page_title":"x{title}"}}]}}"#
        ));
        let title = found[0].page_title.as_ref().unwrap();
        assert_eq!(title.len(), MAX_TITLE - 1);
        assert!(title.starts_with("xé"));

        // It is repaired before it is measured, because that makes it longer.
        let nuls = format!("\"{}\"", r"\u0000".repeat(MAX_TITLE));
        let title = one_link("page_title", &nuls).page_title;
        assert_eq!(title, Some("\u{fffd}".repeat(MAX_TITLE / 3)));
    }

    const COOKIE: &str = r#"{"name":"s3cr3t","value":"s3cr3t","domain":".a.example",
        "hostOnly":false,"path":"/","secure":true,"httpOnly":true,"session":true}"#;

    fn handed_over(from: &str, site: &str, cookies: &str) -> Incoming {
        let message =
            format!(r#"{{"v":1,"id":5,"type":"cookies","site":{site},"cookies":{cookies}{from}}}"#);
        read(message.as_bytes())
    }

    const EDGE: &str = r#","from":{"browser":"edge","version":"0.1.0"}"#;

    #[test]
    fn cookies_go_on_as_the_browser_gives_them() {
        let more = COOKIE.replacen('{', r#"{"sameSite":"lax","storeId":"0","new":[],"#, 1);
        let incoming = handed_over(EDGE, r#""a.example""#, &format!("[{COOKIE},{more}]"));
        let cookie: Cookie = serde_json::from_str(COOKIE).unwrap();
        let request = Request::Cookies {
            site: "a.example".into(),
            cookies: vec![cookie.clone(), cookie],
        };
        assert!(!format!("{incoming:?}").contains("s3cr3t"));
        assert_eq!(incoming.request, Ok(request));
    }

    #[test]
    fn cookies_that_are_none_are_refused_as_a_whole() {
        let refused = |from: &str, site: &str, cookies: &str| {
            let incoming = handed_over(from, site, cookies);
            assert_eq!(incoming.id, Some(5));
            let problem = incoming.request.unwrap_err();
            assert!(!problem.contains("s3cr3t"), "{problem}");
            problem
        };
        let (site, good) = (r#""a.example""#, format!("[{COOKIE}]"));
        for from in [
            "",
            r#","from":"edge""#,
            r#","from":{"version":"1"}"#,
            r#","from":{"browser":"firefox","version":"0.1.0"}"#,
        ] {
            assert_eq!(
                refused(from, site, &good),
                "The message does not say which browser it comes from."
            );
        }
        for site in ["null", "7", r#""\ud83d""#] {
            assert_eq!(refused(EDGE, site, &good), "The site is not valid.");
        }
        for (part, broken) in [
            (r#""value":"s3cr3t""#, r#""value":7"#),
            (r#""value":"s3cr3t""#, r#""value":"s3cr3t\ud83d""#),
            (r#""value":"s3cr3t","#, ""),
            (r#""secure":true"#, r#""secure":"yes""#),
            (
                r#""session":true"#,
                r#""session":false,"expirationDate":"s3cr3t""#,
            ),
        ] {
            let broken = COOKIE.replacen(part, broken, 1);
            assert_ne!(broken, COOKIE);
            let list = format!("[{COOKIE},{broken}]");
            assert_eq!(refused(EDGE, site, &list), "The cookies are not valid.");
        }
        for list in ["null", "{}", r#""s3cr3t""#, r#"["s3cr3t"]"#] {
            assert_eq!(refused(EDGE, site, list), "The cookies are not valid.");
        }
    }

    #[test]
    fn an_add_on_that_is_not_ours_gets_nothing_through() {
        let cookies = format!(r#""type":"cookies","site":"a.example","cookies":[{COOKIE}]"#);
        for body in [
            r#""type":"ping""#,
            r#""type":"show""#,
            r#""type":"add","links":[{"url":"a"}]"#,
            &cookies,
        ] {
            for from in ["", EDGE] {
                let message = format!(r#"{{"v":1,"id":5,{body}{from}}}"#);
                let incoming = super::read(message.as_bytes(), Starter::Stranger);
                assert_eq!((incoming.id, incoming.from), (Some(5), None));
                let problem = incoming.request.unwrap_err();
                assert_eq!(
                    problem,
                    "The message is not from the add-on of All Media Downloader."
                );
                // From ours it is understood.
                let ours = super::read(message.as_bytes(), Starter::Firefox);
                let firefox = Extension::without_version(Browser::Firefox);
                assert_eq!(ours.from, Some(firefox), "{message}");
                assert!(ours.request.is_ok(), "{message}");
            }
        }
    }

    /// Whether it is refused or goes on: neither what is said about a message
    /// nor its `Debug` has anything of a link in it, except its host.
    #[test]
    fn nothing_that_is_said_about_a_message_repeats_it() {
        for link in [
            r#""s3cr3t""#,
            r#"{"s3cr3t":"s3cr3t"}"#,
            r#"{"url":["s3cr3t"]}"#,
            r#"{"url":"https://u:s3cr3t@a.example/s3cr3t\ud83d"}"#,
            r#"{"url":"https://u:s3cr3t@a.example/s3cr3t\u0000"}"#,
            r#"{"url":"https://a.example","page_url":"https://a.example/s3cr3t\ud83d"}"#,
            r#"{"url":"https://a.example","page_title":"s3cr3t\ud83d"}"#,
            r#"{"url":"https://a.example","page_title":["s3cr3t"]}"#,
            r#"{"url":"https://a.example","file_name":"s3cr3t\u0000.s3cr3t"}"#,
            r#"{"url":"https://a.example","headers":"s3cr3t"}"#,
            r#"{"url":"https://a.example","headers":[{"name":"Cookie","value":"s3cr3t\ud83d"},
                {"name":"Cookie","value":"s3cr3t\u0000"},{"name":"s3cr3t","value":null}]}"#,
        ] {
            let message = format!(r#"{{"v":1,"id":5,"type":"add","links":[{link}]}}"#);
            let incoming = read(message.as_bytes());
            assert_eq!(incoming.id, Some(5), "{link}");
            for said in [format!("{incoming:?}"), format!("{incoming:#?}")] {
                assert!(!said.contains("s3cr3t"), "{said}");
            }
            if let Ok(request) = incoming.request
                && let Err(problem) = request.check()
            {
                assert!(!format!("{problem} {problem:?}").contains("s3cr3t"));
            }
        }
    }

    #[test]
    fn a_broken_message_keeps_its_id() {
        let deep = "[".repeat(10_000) + &"]".repeat(10_000);
        for message in [
            r#"{"id":5,"type":"ping"}"#.to_owned(),
            r#"{"v":2,"id":5,"type":"ping"}"#.to_owned(),
            r#"{"v":"1","id":5,"type":"ping"}"#.to_owned(),
            r#"{"v":1,"id":5}"#.to_owned(),
            r#"{"v":1,"id":5,"type":"dance"}"#.to_owned(),
            r#"{"v":1,"id":5,"type":["ping"]}"#.to_owned(),
            r#"{"v":1,"id":5,"type":"add"}"#.to_owned(),
            r#"{"v":1,"id":5,"type":"add","links":{}}"#.to_owned(),
            r#"{"v":1,"id":5,"type":"add","links":[{}]}"#.to_owned(),
            r#"{"v":1,"id":5,"type":"add","links":[{"url":7}]}"#.to_owned(),
            format!(r#"{{"v":1,"id":5,"type":"add","links":{deep}}}"#),
            format!(r#"{{"v":1,"id":5,"type":{deep}}}"#),
        ] {
            let incoming = read(message.as_bytes());
            assert_eq!(incoming.id, Some(5), "{message}");
            assert!(incoming.request.is_err(), "{message}");
        }
    }

    #[test]
    fn without_a_readable_id_nothing_is_asked_of_the_app() {
        let deep = "[".repeat(10_000) + &"]".repeat(10_000);
        for message in [
            "",
            "no",
            "null",
            "{",
            "\u{feff}{}",
            r#"{"v":1,"type":"show"}"#,
            r#"{"v":1,"id":null,"type":"show"}"#,
            r#"{"v":1,"id":"7","type":"show"}"#,
            r#"{"v":1,"id":1.5,"type":"show"}"#,
            r#"{"v":1,"id":7,"type":"show"} x"#,
            &format!(r#"{{"v":1,"id":{deep},"type":"show"}}"#),
            &deep,
            &"[".repeat(10_000),
        ] {
            let incoming = read(message.as_bytes());
            assert_eq!(incoming.id, None, "{message}");
            assert!(incoming.request.is_err(), "{message}");
        }
        assert!(
            read(b"{\"v\":1,\"id\":7,\"type\":\"\xff\"}")
                .request
                .is_err()
        );
    }

    #[test]
    fn answers_have_the_form_of_the_contract() {
        let json = |answer: Answer| String::from_utf8(answer.json().unwrap()).unwrap();
        assert_eq!(json(Answer::taken(Some(9))), r#"{"id":9,"ok":true}"#);
        let without = |message: &str| {
            let left_out = vec![LeftOut {
                number: 2,
                message: message.to_owned(),
            }];
            json(Answer::taken_without(Some(9), left_out))
        };
        assert_eq!(
            without("No."),
            r#"{"id":9,"ok":true,"left_out":[{"number":2,"message":"No."}]}"#
        );
        assert!(without(&"\u{1}".repeat(1 << 20)).len() < 4096);
        assert_eq!(
            json(Answer::running(Some(7), false)),
            format!(
                r#"{{"id":7,"ok":true,"running":false,"version":"{}"}}"#,
                env!("CARGO_PKG_VERSION")
            )
        );
        for (code, name) in [
            (Code::NotRunning, "not_running"),
            (Code::Refused, "refused"),
            (Code::BadRequest, "bad_request"),
            (Code::Version, "version"),
            (Code::UnknownOutcome, "unknown_outcome"),
        ] {
            assert_eq!(
                json(Answer::failed(Some(9), code, "No.")),
                format!(r#"{{"id":9,"ok":false,"error":"{name}","message":"No."}}"#)
            );
        }
        let long = json(Answer::failed(
            None,
            Code::Refused,
            &"\u{1}".repeat(1 << 20),
        ));
        assert!(long.len() < 4096 && long.starts_with(r#"{"id":null,"#));
    }
}
