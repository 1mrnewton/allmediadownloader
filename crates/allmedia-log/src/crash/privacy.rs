//! What may be in a report. The user can post it in public, so it holds less
//! than the log, and a rule here would rather take too much.

use std::{cmp::Reverse, env, fs, path::PathBuf};

use crate::line::{Keep, one_line, without_debug_links, without_link_secrets};

/// Stands for what was taken out.
const GONE: &str = "…";

/// The text as a report may hold it. Line breaks stay.
pub(super) fn clean(text: &str, home: &Home) -> String {
    // The home folder first, while it is whole: with a space in its name a
    // `file://` link would end inside it.
    let text = home.hide(text);
    // Before anything that could take one of the quotes in it.
    let text = without_debug_links(&text, Keep::Host);
    // What is known by the word before it comes before the links: the log
    // writes a line break as `\n`, which ends no link, and that word would go
    // with the link in front of it.
    let text = without_header_values(&text);
    let text = without_tokens(&text);
    let text = without_link_secrets(&text, Keep::Host);
    let text = without_loose_secrets(&text);
    let lines: Vec<String> = text.lines().map(one_line).collect();
    lines.join("\n")
}

/// The user's home folder, whose name is mostly the user's.
#[derive(Debug, Default)]
pub(super) struct Home {
    /// Every way to write it, the longest first.
    spellings: Vec<String>,
}

impl Home {
    pub(super) fn detect() -> Self {
        Self::at(env::home_dir())
    }

    fn at(folder: Option<PathBuf>) -> Self {
        // The system names files by the real folder where this is a link.
        let real = folder.as_deref().and_then(|f| fs::canonicalize(f).ok());
        let mut spellings: Vec<String> = folder
            .into_iter()
            .chain(real)
            // `/` would be found in every path.
            .filter(|f| f.is_absolute() && f.parent().is_some())
            .map(|f| f.to_string_lossy().trim_end_matches(is_slash).to_owned())
            .collect();
        spellings.sort_by_key(|s| Reverse(s.len()));
        spellings.dedup();
        Self { spellings }
    }

    /// The text with `~` for the home folder.
    pub(super) fn hide(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(first) = rest.chars().next() {
            let found = self.spellings.iter().find_map(|s| path_at(rest, s));
            if let Some(len) = found {
                out.push('~');
                rest = &rest[len..];
            } else {
                out.push(first);
                rest = &rest[first.len_utf8()..];
            }
        }
        out
    }
}

fn is_slash(c: char) -> bool {
    matches!(c, '/' | '\\')
}

/// The length of `path` at the start of `text`. Any slashes stand for any
/// others, because a quoted Windows path has two for one, and the case of
/// letters does not count, as it does not for most file systems.
fn path_at(text: &str, path: &str) -> Option<usize> {
    // `C:` has no slash before it. A longer run of them, as in `file:///`,
    // is not all the path's.
    let mut rest = match path.strip_prefix(is_slash) {
        Some(_) => text.strip_prefix(is_slash)?,
        None => text,
    };
    for (n, part) in path.split(is_slash).filter(|p| !p.is_empty()).enumerate() {
        if n > 0 {
            let bare = rest.trim_start_matches(is_slash);
            if bare.len() == rest.len() {
                return None;
            }
            rest = bare;
        }
        if !rest.get(..part.len())?.eq_ignore_ascii_case(part) {
            return None;
        }
        rest = &rest[part.len()..];
    }
    // `/home/ama` is no part of `/home/amanda`.
    let ends = !rest.starts_with(char::is_alphanumeric);
    ends.then(|| text.len() - rest.len())
}

/// Headers that say who the user is to a site.
const HEADERS: [&str; 2] = ["cookie", "authorization"];

/// The text without what follows the name of such a header, in any of the
/// ways a request is written into a message: `Cookie: a=b`, `cookie="a=b"`,
/// `("set-cookie", "a=b")`, `Cookie { value: "b" }`, `bad cookie Some("a=b")`.
fn without_header_values(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let last_sign = last_sign(&lower);
    let mut out = String::with_capacity(text.len());
    // Up to where the text has been copied, and up to where it was read.
    let (mut copied, mut read) = (0, 0);
    while let Some(after) = after_header_name(&lower, read) {
        // Without a sign behind it the name is a word in a sentence, and so
        // are those that follow.
        if last_sign.is_none_or(|sign| sign < after) {
            break;
        }
        read = after;
        if let Some((start, end)) = header_value(&lower, after) {
            out.push_str(&text[copied..start]);
            out.push_str(GONE);
            (copied, read) = (end, end);
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// What can stand between a header's name and its value.
fn is_between(c: char) -> bool {
    c.is_whitespace() || "\"'`\\,:=>()[]{}".contains(c)
}

/// Where the last sign is that a sentence has no use for: it may be what tells
/// the name of a header from its value. One that only closes the text, as the
/// quote behind all of it, does not count.
fn last_sign(text: &str) -> Option<usize> {
    let closes = |c: char| c.is_whitespace() || "\"'`\\,)]}".contains(c);
    let bytes = text.trim_end_matches(closes).as_bytes();
    (0..bytes.len()).rfind(|&at| {
        let before = at.checked_sub(1).map(|at| bytes[at]);
        let in_word = before.is_some_and(|b| b.is_ascii_alphanumeric());
        match bytes[at] {
            // `cookie::Jar` is a name in code.
            b':' if in_word => bytes.get(at + 1) != Some(&b':'),
            b':' => before != Some(b':'),
            // One behind a letter closes a quote, or is an apostrophe.
            b'\'' | b'`' => !in_word,
            // A line break or a tab, which a backslash may stand for.
            c => c.is_ascii_control() || b"\\\";=>([{".contains(&c),
        }
    })
}

/// The end of the next name of a header, its plural and the like included.
fn after_header_name(lower: &str, from: usize) -> Option<usize> {
    let bytes = lower.as_bytes();
    let (start, name) = (from..bytes.len()).find_map(|at| {
        let name = HEADERS
            .iter()
            .find(|n| bytes[at..].starts_with(n.as_bytes()));
        Some((at, name?))
    })?;
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let mut end = start + name.len();
    loop {
        let rest = &lower[end..];
        end += rest.find(|c| !in_name(c)).unwrap_or(rest.len());
        // `cookie::Jar`
        if !lower[end..].starts_with("::") {
            return Some(end);
        }
        end += 2;
    }
}

/// Where the value of a header is, given what follows the header's name. There
/// is a sign somewhere behind the name.
fn header_value(lower: &str, after: usize) -> Option<(usize, usize)> {
    let rest = &lower[after..];
    let between = &rest[..rest.find(|c| !is_between(c))?];
    let start = after + between.len();
    let first = lower[start..].lines().next().unwrap_or_default();
    // Where the value ends is known only if it stands right behind the name and
    // its sign, on the same line, and has all of its brackets there. If it does
    // not, it may be anywhere below: `{:#?}` writes all but the plainest values
    // over many lines, and `assert_eq!` writes both below its message.
    let sign = between.trim_start_matches(['\\', '"', '\'', '`']);
    let is_whole = sign.contains(['"', ':', '='])
        && !sign.contains(['(', '[', '{', '\n'])
        && !leaves_open(first)
        && !first.trim_end().ends_with(':');
    let end = if is_whole {
        end_of_folded_line(lower, start)
    } else {
        lower.len()
    };
    // The name may be a part of a login or a query. What is before it there is
    // as private, and known for that only by an `@` or `=` that goes with the
    // value.
    let is_space = char::is_whitespace;
    let before = lower[..after].rsplit(is_space).next().unwrap_or_default();
    let word = after - before.len();
    let behind = rest.split(is_space).next().unwrap_or_default();
    let start = if behind.contains('@') || behind.contains("%40") {
        word
    } else {
        let login = before.rfind('@').max(before.rfind("%40")).unwrap_or(0);
        let query = before[login..].find(['?', '#', '&']);
        query.map_or(start, |query| word + login + query)
    };
    Some((start, end))
}

/// Whether a bracket is opened in the line and not closed there.
fn leaves_open(line: &str) -> bool {
    let mut open = Vec::new();
    for c in line.chars() {
        match c {
            '(' => open.push(')'),
            '[' => open.push(']'),
            '{' => open.push('}'),
            _ if open.last() == Some(&c) => {
                open.pop();
            }
            _ => {}
        }
    }
    !open.is_empty()
}

/// The end of the line that `at` is in, and of the lines below it that are
/// indented deeper: a header may go on there.
fn end_of_folded_line(text: &str, at: usize) -> usize {
    let start = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let indent = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let own = indent(&text[start..]);
    let mut end = start;
    for (n, line) in text[start..].split('\n').enumerate() {
        if n > 0 && indent(line) <= own {
            break;
        }
        end += line.len() + 1;
    }
    end - 1
}

/// The text without the word after `Bearer` and `Basic`.
fn without_tokens(text: &str) -> String {
    let mut token_next = false;
    each_word(text, |word, out| {
        out.push_str(if token_next { GONE } else { word });
        let word = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        let word = word.to_ascii_lowercase();
        // Not the whole word: in the log it may be `\nBearer`.
        token_next = word.ends_with("bearer") || word.ends_with("basic");
    })
}

/// The text without what looks like a login or a query, though no link was
/// found there.
fn without_loose_secrets(text: &str) -> String {
    each_word(text, push_word)
}

/// The text with every word as `write` writes it.
fn each_word(text: &str, mut write: impl FnMut(&str, &mut String)) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        if !word.is_empty() {
            write(word, &mut out);
        }
        out.push_str(&piece[word.len()..]);
    }
    out
}

fn push_word(word: &str, out: &mut String) {
    let lower = word.to_ascii_lowercase();
    // A link that was encoded as a whole.
    if let Some(at) = lower.find("%3a%2f%2f") {
        out.push_str(&word[..at]);
        out.push_str(GONE);
        return;
    }
    // A login without a link, or the user's e-mail address.
    let at = word.rfind('@').max(lower.rfind("%40"));
    let mut word = word;
    if let Some(at) = at.filter(|&at| word[..at].contains(char::is_alphanumeric)) {
        out.push_str(GONE);
        word = &word[at..];
    }
    // The query of a link without its scheme, or the end of a broken one.
    let query = word
        .find(['?', '#', '&'])
        .filter(|&at| word[at..].contains('='));
    match query {
        Some(at) => {
            out.push_str(&word[..=at]);
            out.push_str(GONE);
        }
        None => out.push_str(word),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fmt::{self, Debug},
        time::SystemTime,
    };

    use super::{
        super::{About, Report, report::Facts},
        *,
    };

    fn home(path: &str) -> Home {
        Home {
            spellings: vec![path.to_owned()],
        }
    }

    #[test]
    fn the_home_folder_is_a_tilde() {
        let ama = home("/home/ama");
        for (given, kept) in [
            (
                "can't open /home/ama/Downloads/a.mp4",
                "can't open ~/Downloads/a.mp4",
            ),
            ("in /home/ama. Try again", "in ~. Try again"),
            ("\"/home/ama\"", "\"~\""),
            ("/home/ama", "~"),
            ("/home/AMA/x /home//ama/y", "~/x ~/y"),
            ("/home/ama-old/x", "~-old/x"),
            ("/mnt/home/ama/x", "/mnt~/x"),
            // Somebody else.
            ("/home/amanda/x", "/home/amanda/x"),
            ("/home/amá/x", "/home/amá/x"),
            ("/homes/ama", "/homes/ama"),
            ("home/ama", "home/ama"),
            ("/home/am", "/home/am"),
        ] {
            assert_eq!(ama.hide(given), kept, "{given}");
        }
        let windows = home(r"C:\Users\Ama Owusu");
        for (given, kept) in [
            (r"C:\Users\Ama Owusu\a.mp4", r"~\a.mp4"),
            (r#""C:\\Users\\Ama Owusu\\a.mp4""#, r#""~\\a.mp4""#),
            ("c:/users/ama owusu/a.mp4", "~/a.mp4"),
            (r"\\?\C:\Users\Ama Owusu\a", r"\\?\~\a"),
            (r"D:\Users\Ama Owusu", r"D:\Users\Ama Owusu"),
        ] {
            assert_eq!(windows.hide(given), kept, "{given}");
        }
        assert_eq!(home("/home/אמה").hide("in /home/אמה/x"), "in ~/x");
    }

    #[test]
    fn a_home_that_is_no_folder_of_its_own_hides_nothing() {
        for folder in [None, Some("/"), Some(""), Some(".")] {
            let home = Home::at(folder.map(PathBuf::from));
            assert_eq!(home.hide("/a/. b"), "/a/. b", "{folder:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_home_that_is_a_link_is_hidden_by_both_names() {
        let folder = crate::testing::Folder::new("home-link");
        let real = folder.path().join("disk").join("ama");
        fs::create_dir_all(&real).unwrap();
        let link = folder.path().join("home");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let home = Home::at(Some(link.clone()));
        let real = real.canonicalize().unwrap();
        let text = format!("{}/x {}/y", link.display(), real.display());
        assert_eq!(home.hide(&text), "~/x ~/y");
    }

    #[test]
    fn header_values_are_left_out() {
        for (given, kept) in [
            ("Cookie: sid=S; b=S", "Cookie: …"),
            ("sent cookie=sid=S for a", "sent cookie=…"),
            ("Set-Cookie:sid=S\nnext", "Set-Cookie:…\nnext"),
            ("authorization: Bearer S", "authorization: …"),
            ("Proxy-Authorization = Basic S", "Proxy-Authorization = …"),
            (r#"{"cookie": "a=S", "x": 1}"#, r#"{"cookie": "…"#),
            (r#"{\"Cookie\":\"a=S\"}"#, r#"{\"Cookie\":\"…"#),
            (r#"[("cookie", "a=S")]"#, r#"[("cookie", "…"#),
            (
                "(\n    \"Cookie\",\n    \"a=S\",\n)",
                "(\n    \"Cookie\",\n    \"…",
            ),
            (
                "Cookie {\n  name: \"sid\",\n  value: \"S\",\n}",
                "Cookie {\n  …",
            ),
            ("cookies: [\n  \"a=S\",\n  \"b=S\"\n]", "cookies: [\n  \"…"),
            ("Authorization(\"S\")", "Authorization(\"…"),
            (
                "R {\n  cookie: Some(\n    \"S\",\n  ),\n  n: 1,\n}",
                "R {\n  cookie: …",
            ),
            ("cookie: Jar { sid: [\nS", "cookie: …"),
            ("cookie: Jar(\"a]\", {\nS", "cookie: …"),
            // A field that is whole on its line, and a header that is not.
            (
                "R {\n  cookie: Some(\"S\"),\n  n: 1,\n}",
                "R {\n  cookie: …\n  n: 1,\n}",
            ),
            ("Cookie: a=S;\n b=S\n\tc=S\nHost: a", "Cookie: …\nHost: a"),
            ("  Cookie: S\n    S\n  x\n    y", "  Cookie: …\n  x\n    y"),
            ("Cookie: S\n\n next", "Cookie: …\n\n next"),
            ("Cookie sid=S; b=S", "Cookie …"),
            // In a sentence, up to the end of the text.
            ("bad cookie Some(\n  \"S\",\n)\nnext", "bad cookie …"),
            ("bad cookie value: S\nnext", "bad cookie …"),
            ("bad cookie S: too long", "bad cookie …"),
            ("bad cookie 'S'", "bad cookie '…"),
            ("no cookie of a.test\nS", "no cookie …"),
            ("wrong cookie\n  left: \"S\"", "wrong cookie\n  …"),
            ("wrong cookie\\n  left: 1", "wrong cookie\\…"),
            ("no \"cookie\" header in\nS", "no \"cookie\" …"),
            ("cookie: this one:\nS", "cookie: …"),
            ("cookie.value: S", "cookie…"),
            ("bad cookie S==", "bad cookie …"),
            ("bad cookie ::S", "bad cookie ::…"),
            ("bad cookie S; Secure", "bad cookie …"),
            ("a.test/v?S+cookie/=S; x", "a.test/v…"),
            ("S@h.test/cookies: x", "S@h.test/cookies: …"),
            ("mail S.cookies@h.test: no", "mail …"),
            ("to ftp:/S-cookie:S@h.test/x\nnext", "to …\nnext"),
            ("cookie::Jar: S\nnext", "cookie::Jar: …\nnext"),
            ("cookie_header=S", "cookie_header=…"),
            ("COOKIE => S", "COOKIE => …"),
            // Words and names in code.
            ("the cookie file is damaged", "the cookie file is damaged"),
            (
                "\"the cookies' file is damaged\"",
                "\"the cookies' file is damaged\"",
            ),
            (
                "a: the cookie's file is damaged\n",
                "a: the cookie's file is damaged\n",
            ),
            (
                "cookie::parse in cookie::Jar",
                "cookie::parse in cookie::Jar",
            ),
            ("no cookies.", "no cookies."),
            ("cookies", "cookies"),
            ("allmedia_net::cookie::Jar", "allmedia_net::cookie::Jar"),
            ("cookie: ", "cookie: "),
        ] {
            assert_eq!(without_header_values(given), kept, "{given}");
        }
    }

    #[test]
    fn logins_and_queries_are_found_without_a_link() {
        for (given, kept) in [
            ("a.test/v?token=S&b=1 failed", "a.test/v?… failed"),
            ("a.test/v#access_token=S", "a.test/v#…"),
            ("two words&sig=S", "two words&…"),
            ("ftp:/u:S@h.test/x", "…@h.test/x"),
            ("u%3AS%40h.test/x", "…%40h.test/x"),
            ("mail ama@h.test now", "mail …@h.test now"),
            ("https%3A%2F%2Fa.test%2Fv%3Ft%3DS n", "https… n"),
            // Ordinary text.
            ("what? a = b", "what? a = b"),
            ("song #1 (@name) R&B", "song #1 (@name) R&B"),
            ("  two  spaces ", "  two  spaces "),
        ] {
            assert_eq!(without_loose_secrets(given), kept, "{given}");
        }
    }

    #[test]
    fn the_word_after_bearer_is_left_out() {
        for (given, kept) in [
            ("used Bearer S.S-S here", "used Bearer … here"),
            ("scheme=\"Basic  S\" x", "scheme=\"Basic  … x"),
            ("bearer basic S", "bearer … …"),
            ("a bearer", "a bearer"),
        ] {
            assert_eq!(without_tokens(given), kept, "{given}");
        }
    }

    #[test]
    fn a_cleaned_text_keeps_its_lines_and_nothing_hidden() {
        let ama = home("/Users/ama kofi");
        let text = "assertion failed\n  left: \"file:///Users/ama kofi/a b.mp4\"\r\n\
                    right: https://u:S@a.test/v?t=S\nCookie: S\n\u{1b}[31m\u{202e}end";
        assert_eq!(
            clean(text, &ama),
            "assertion failed\n  left: \"file://~ b.mp4\"\nright: https://a.test\nCookie: …\n\
             \\u{1b}[31m\\u{202e}end"
        );
        // A quote ends a link: what is left of its password is found too.
        assert!(!clean("https://u:p\"SECRET@a.test/v?t=SECRET", &ama).contains("SECRET"));
    }

    /// Ways in which a request that has this header is printed over many lines.
    fn wrapped_header(name: &str) -> Vec<String> {
        #[derive(Debug)]
        #[expect(dead_code, reason = "only printed")]
        struct Named<'a, T> {
            name: &'a str,
            sensitive: bool,
            value: T,
        }
        // A field cannot have its name from a variable.
        fn request(name: &str, value: &dyn Debug) -> String {
            let field = name.to_lowercase().replace('-', "_");
            let request = fmt::from_fn(|f| {
                f.debug_struct("Request")
                    .field("method", &"GET")
                    .field(&field, value)
                    .field("retries", &3)
                    .finish()
            });
            format!("{request:#?}")
        }
        let (one, two) = ("sid=SECRET; b=SECRET", "Digest SECRET, n=\"SECRET\"");
        let nested = Named {
            name: "sid",
            sensitive: true,
            value: Some([one, two]),
        };
        let values: [&dyn Debug; 9] = [
            &one,
            &Some(one),
            &Some(Some(two)),
            &Ok::<_, ()>(two),
            &nested,
            &Some(&nested),
            &[one, two],
            &(1, one, two),
            &BTreeMap::from([("sid", one), ("b", two)]),
        ];
        let mut texts = Vec::new();
        for value in values {
            texts.push(request(name, value));
            texts.push(format!("{:#?}", BTreeMap::from([(name, value), ("x", &1)])));
            let accept: &dyn Debug = &"*/*";
            texts.push(format!("{:#?}", [("accept", accept), (name, value)]));
            texts.push(format!("{:#?}", Some((name, 1, value))));
            let (sensitive, name) = (true, name);
            texts.push(format!(
                "{:#?}",
                [Named {
                    name,
                    sensitive,
                    value
                }]
            ));
        }
        // The same values in a sentence, on one line and on many.
        #[derive(Debug)]
        #[expect(dead_code, reason = "only printed")]
        struct Jar<'a>(&'a str, u8);
        let jar = Jar(one, 1);
        let values: [&dyn Debug; 9] = [
            &one,
            &Some(one),
            &Some(two),
            &nested,
            &jar,
            &[one, two],
            &(1, one, two),
            &BTreeMap::from([("sid", one), ("b", two)]),
            &format!("{name}: {one}"),
        ];
        let printed = values.map(|value| [format!("{value:?}"), format!("{value:#?}")]);
        let printed = printed.iter().flatten().map(String::as_str);
        for value in printed.chain([one, two]) {
            texts.extend([
                format!("bad {name} {value}"),
                format!("bad {name} value: {value}"),
                format!("bad {name}\n{value}"),
                format!("bad {name}:\n{value}"),
                format!("bad {name}: this is what it was:\n{value}"),
                format!("no {name} in {value}"),
                format!("{name} for a.test: {value}"),
                format!("{name} of a.test\n{value}"),
                format!("{name}.value: {value}"),
                format!("{name}::Jar: {value}"),
                format!("invalid `{name}` header {value}"),
                format!("invalid \"{name}\" header\n{value}"),
            ]);
        }
        // As `assert_eq!` prints its two values and the message it was given.
        for message in ["", " of a.test", " (a.test)", " is not \"x\"", "."] {
            for (left, right) in [(one, "x"), ("x", two)] {
                texts.push(format!(
                    "assertion `left == right` failed: {name}{message}\n  left: {left:?}\n right: {right:?}"
                ));
            }
        }
        // Without a sign that a header has: a value in the quotes of a sentence,
        // one that ends before its first sign, a line of a cookies.txt.
        for text in [
            "'SECRET'",
            "`SECRET`",
            "-> SECRET",
            "SECRET: too long",
            "SECRET==",
            "SECRET; Secure; HttpOnly",
            "SECRET (os error 22)",
            "line .a.test\tTRUE\t/\tTRUE\t0\tsid\tSECRET",
        ] {
            texts.push(format!("bad {name} {text}"));
        }
        // A login with that word in it.
        for text in ["https://SECRET", "SECRET", "x=1 SECRET"] {
            texts.push(format!("{text}{name}@h.test/v?t=SECRET"));
            texts.push(format!("{text}{name}:SECRET@h.test/v: refused"));
        }
        // A line that was folded.
        texts.push(format!(
            "GET /\n{name}: sid=SECRET;\n b=SECRET\n\tc=SECRET\nHost: a"
        ));
        texts.push(format!("  {name}: sid=SECRET;\n    b=SECRET\n  x: 1"));
        texts
    }

    /// The text of a report with this message, and the title and body that its
    /// link fills in.
    fn published(message: &str) -> (String, String) {
        let facts = Facts {
            about: About {
                name: "An App",
                version: "1",
            },
            time: SystemTime::UNIX_EPOCH,
            thread: "main",
            place: "a.rs:1:2",
            message,
        };
        let report = Report::parse(PathBuf::from("crash.txt"), facts.text()).unwrap();
        let link = url::Url::parse(&report.issue_url("ama/app")).unwrap();
        let filled: String = link.query_pairs().map(|(_, value)| value).collect();
        assert!(filled.contains("Message: "), "{filled}");
        (report.text().to_owned(), filled)
    }

    /// A secret stays one in the forms a text takes on its way into a report:
    /// as it is, in one line of the log, and quoted once or twice.
    #[test]
    fn no_form_of_a_text_keeps_a_secret() {
        let ama = home("/Users/ama kofi");
        let before = [
            "",
            "failed: ",
            "GET https://a.test/v\n",
            "x=\"y\"\n",
            "a\tb\n",
        ];
        let after = ["", " (os error 2)", "\nnext line", "\", \"b"];
        let url = url::Url::parse(
            "https://SECRET:SECRET@h.test/SECRET/v?SECRET=cookie=}SECRET#basic}SECRET",
        )
        .unwrap();
        let failed: Result<(), _> = Err(&url);
        let debugged = [
            format!("{url:?}"),
            format!("{url:#?}"),
            format!("{failed:?}"),
            format!("[\n    {url:#?},\n    {url:?},\n]"),
        ];
        let headers: Vec<String> = [
            "Cookie",
            "Set-Cookie",
            "Authorization",
            "Proxy-Authorization",
        ]
        .into_iter()
        .flat_map(wrapped_header)
        .collect();
        let written = [
            "https://u:SECRET@h.test/v",
            "https://SECRET@h.test/v",
            "https://h.test/SECRET?a=SECRET&b=SECRET#SECRET",
            "https://h.test/v?next=https://u:SECRET@h.test/SECRET",
            "https://u:1/SECRET@h.test/v?a=SECRET",
            "magnet:?xt=urn:btih:SECRET&tr=http://t.test/SECRET",
            r#"{"src":"https:\/\/u:SECRET@h.test\/SECRET\/v.mp4?SECRET"}"#,
            r"https:\u002F\u002Fh.test\u002FSECRET\u002Fv.mp4?a=1\u0026b=SECRET",
            "https%3A%2F%2Fu%3ASECRET%40h.test%2Fv%3Fa%3DSECRET",
            "h.test/v?a=SECRET&b=SECRET",
            "u:SECRET@h.test/v",
            "Cookie: SECRET=SECRET; SECRET",
            "cookie=SECRET; SECRET=SECRET",
            "Set-Cookie: a=SECRET; Path=/; Domain=SECRET",
            "Authorization: Bearer SECRET",
            "Authorization: Digest username=\"SECRET\", nonce=\"SECRET\"",
            "Bearer SECRET",
            "[(\"cookie\", \"a=SECRET; b=SECRET\"), (\"authorization\", \"Basic SECRET\")]",
            "{\"Cookie\": \"SECRET=SECRET\"}",
            "Cookie { name: \"SECRET\", value: \"SECRET\" }",
            "/Users/ama kofi/x.mp4",
            "file:///Users/ama kofi/x.mp4",
        ];
        for text in written
            .into_iter()
            .chain(debugged.iter().chain(&headers).map(String::as_str))
        {
            for before in before {
                for after in after {
                    let raw = format!("{before}{text}{after}");
                    let quoted = format!("{raw:?}");
                    for form in [&raw, &one_line(&raw), &quoted, &format!("{quoted:?}")] {
                        let (report, issue) = published(&clean(form, &ama));
                        for kept in [report, issue] {
                            let private = kept.contains("SECRET") || kept.contains("kofi");
                            assert!(!private, "{form}\n{kept}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_long_text_takes_no_time() {
        let ama = home("/Users/ama");
        for part in [
            "cookie",
            "cookie=a ",
            "Cookie: a\n",
            "cookie ",
            "cookie:a@b\n",
            "/Users/am",
            "a@b?",
            "[",
            "\\",
        ] {
            let text = part.repeat(20_000);
            let start = std::time::Instant::now();
            clean(&text, &ama);
            assert!(start.elapsed().as_secs() < 5, "{part}");
        }
    }
}
