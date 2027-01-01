//! Hand-written argument parsing. The CLI is small enough that `clap` would
//! cost more (build time, binary size, dependencies) than it saves.
//!
//! Of what the user typed, an error repeats only what can be no login, cookie
//! or token: not a header, and not an argument that stands where none belongs.
//! A header without quotes falls apart into such arguments.

use std::{ffi::OsString, path::PathBuf};

use allmedia_extract::Selector;

use crate::items::Items;

pub(crate) const USAGE: &str = "\
amd: All Media Downloader

USAGE:
    amd get <URL> [OPTIONS]     Download a file, the video or audio on a page, or
                                all files of a torrent
    amd info <URL> [OPTIONS]    Show the formats on a page, the items of a list,
                                or a file's name, size and type
    amd --help | --version

In place of <URL> there can be a magnet link or the path of a .torrent file.

GET OPTIONS:
    -o, --output <FILE>         Save to this exact path (.gz or the like is
                                added if the server sends the file packed)
        --force                 With --output: replace the file if it exists
    -d, --dir <DIR>             Save into this folder, named after the media's
                                title or the server's filename
    -f, --format <SELECTOR>     Which format of a page's media to download
                                (default bv*+ba/b/ba: the best video and the best
                                sound in one file, else the best audio)
        --items <ITEMS>         Which items of a list to download, by their numbers
                                in `amd info`: 1,3-5 for example, or all. More
                                than one needs --dir and not --output
    -c, --connections <N>       Connections at a time, 1 to 32 (default 8). The
                                picture and the sound of a stream share them, and
                                with 1 they take turns. Many servers allow fewer;
                                then fewer are used
    -l, --limit <RATE>          Speed limit, e.g. 500K, 2M, 1.5MB (per second).
                                As everywhere here, 1K is 1024 bytes

OPTIONS OF GET AND INFO:
    -H, --header <'K: V'>       Extra request header (repeatable)
    -v, --verbose               Show the log while the command runs, in more detail

A value can also be attached to its option: --items=1-3, or -c8. After --
nothing is an option any more, so a link can begin with a dash.

Without --output or --dir, files are saved in the folder that
ALLMEDIA_DOWNLOAD_DIR names, else in the current folder.

A few formats need ffmpeg to become one file. It is looked for in the folders
of PATH and where it is mostly installed, or only in the folder that
ALLMEDIA_FFMPEG_DIR names.

TORRENTS:
amd get takes a magnet link, a .torrent file or a link to one. All the files
of the torrent are downloaded, under their own names. While that goes on,
others can get from you what you have so far. With the last piece it ends, and
nothing is sent any more. Of the options for get, only --dir and --limit go
with a torrent; --connections counts for nothing. With --output or --items, a
link to a .torrent file downloads that file itself.
If ALLMEDIA_TORRENT_IP is an IP address, others can connect to you at that one
only. With 127.0.0.1 nobody else can, and the DHT isn't asked for others who
have the torrent. Its trackers still are.

FORMAT EXAMPLES:
    -f 'b[res<=?720]'           The best single file up to 720p
    -f 'b[ext=webm]/b'          WebM if there is one, else the best
    -f ba                       Audio only
    -f <ID>                     The format with this id in `amd info`
    -f '<ID>+ba'                The same with the best sound, if it has none

Press Ctrl-C to pause. Run the same command again to resume. With --items that
also goes for a run in which some items failed: only those are tried again.
Closing the terminal pauses too, unless the command was started with nohup.

EXIT CODES:
    0      Done. For `get`: every file asked for is complete
    1      It failed. With --items: at least one item did
    2      The command is wrong: an unknown option or item, say, or no link
    130    Stopped with Ctrl-C or by the system, so not everything is complete

What happened, and why a download failed, is in the log file. It holds no
logins, no header values and no queries of links. At 1 MB it is renamed to
amd.log.1 and a new one starts; if several commands do that at the same
moment, all that was in it can be lost. ALLMEDIA_LOG sets how much is written:
error, warn, info (the default) or debug.";

/// The most `-c` takes. More would only be refused, or slow the server down
/// for others.
const MAX_CONNECTIONS: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Get(GetArgs),
    Info(InfoArgs),
    Help,
    Version,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct InfoArgs {
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    /// Copy the log to standard error, with more in it.
    pub(crate) verbose: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GetArgs {
    pub(crate) url: String,
    pub(crate) output: Option<PathBuf>,
    /// Replace the file at `output`.
    pub(crate) force: bool,
    pub(crate) dir: Option<PathBuf>,
    /// A format selector that can be read, as typed.
    pub(crate) format: Option<String>,
    /// Which items of a list.
    pub(crate) items: Option<Items>,
    pub(crate) connections: Option<usize>,
    pub(crate) limit: Option<u64>,
    pub(crate) headers: Vec<(String, String)>,
    /// Copy the log to standard error, with more in it.
    pub(crate) verbose: bool,
}

/// The arguments as text. One that is none is refused, also when it is a path
/// the system would take: the core saves paths as text, and would look for the
/// file somewhere else next time.
pub(crate) fn readable(args: impl IntoIterator<Item = OsString>) -> Result<Vec<String>, String> {
    (1..)
        .zip(args)
        .map(|(n, arg)| {
            arg.into_string()
                .map_err(|_| format!("argument {n} isn't valid text (UTF-8)"))
        })
        .collect()
}

pub(crate) fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let Some(cmd) = args.next() else {
        return Ok(Command::Help);
    };
    match cmd.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" => Ok(Command::Version),
        "info" => parse_info(args),
        "get" => parse_get(args),
        // A link here is a forgotten `get`, and may hold a login or a token.
        other if other.contains(['/', ':', '@']) => {
            Err("`amd` needs a command before the link: `amd get` or `amd info`".into())
        }
        other if other.bytes().all(|b| b.is_ascii_alphabetic()) => {
            Err(format!("unknown command `{other}`"))
        }
        _ => Err("the first word must be a command: `get` or `info`".into()),
    }
}

fn parse_info(args: impl Iterator<Item = String>) -> Result<Command, String> {
    let Some(typed) = typed("info", args)? else {
        return Ok(Command::Help);
    };
    Ok(Command::Info(InfoArgs {
        url: typed.url,
        headers: typed.headers,
        verbose: typed.verbose,
    }))
}

fn parse_get(args: impl Iterator<Item = String>) -> Result<Command, String> {
    let Some(out) = typed("get", args)? else {
        return Ok(Command::Help);
    };
    if out.output.is_some() && out.dir.is_some() {
        return Err("use either --output or --dir, not both".into());
    }
    if out.output.is_some() && out.items.as_ref().is_some_and(|items| !items.is_single()) {
        return Err(
            "--output names one file, and these --items can be several; use --dir instead".into(),
        );
    }
    if out.force && out.output.is_none() {
        return Err("--force only goes with --output".into());
    }
    Ok(Command::Get(out))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Name {
    Output,
    Force,
    Dir,
    Format,
    Items,
    Connections,
    Limit,
    Header,
    Verbose,
    Help,
}

/// An option, and all there is to know about it before its value is read.
#[derive(Debug)]
struct Known {
    name: Name,
    /// With the dash, as everywhere here.
    short: Option<&'static str>,
    long: &'static str,
    /// What its value is. `None`: it takes none.
    needs: Option<&'static str>,
    /// It goes with `amd get` only.
    of_get: bool,
}

/// The options, in the order of the help.
const OPTIONS: [Known; 10] = {
    const fn known(
        name: Name,
        short: Option<&'static str>,
        long: &'static str,
        needs: Option<&'static str>,
    ) -> Known {
        Known {
            name,
            short,
            long,
            needs,
            of_get: !matches!(name, Name::Header | Name::Verbose | Name::Help),
        }
    }
    const FILE: Option<&str> = Some("the name of a file");
    const FOLDER: Option<&str> = Some("the name of a folder");
    const HEADER: Option<&str> = Some("a value like 'Name: value'");
    [
        known(Name::Output, Some("-o"), "--output", FILE),
        known(Name::Force, None, "--force", None),
        known(Name::Dir, Some("-d"), "--dir", FOLDER),
        known(Name::Format, Some("-f"), "--format", Some("a format")),
        known(Name::Items, None, "--items", Some("the numbers of items")),
        known(
            Name::Connections,
            Some("-c"),
            "--connections",
            Some("a number"),
        ),
        known(Name::Limit, Some("-l"), "--limit", Some("a speed")),
        known(Name::Header, Some("-H"), "--header", HEADER),
        known(Name::Verbose, Some("-v"), "--verbose", None),
        known(Name::Help, Some("-h"), "--help", None),
    ]
};

impl Known {
    /// The option that is written like this, whichever command it goes with.
    fn find(written: &str) -> Option<&'static Self> {
        let is_it = |known: &&Self| known.long == written || known.short == Some(written);
        OPTIONS.iter().find(is_it)
    }

    fn goes_with(&self, command: &str) -> bool {
        command == "get" || !self.of_get
    }
}

/// What follows the word `command`. An option can stand anywhere, its value
/// behind it or attached to it: `--items 1-3`, `--items=1-3`, `-c 8`, `-c8`,
/// `-c=8`. Behind `--` nothing is an option. `None`: the user wants the help.
fn typed(command: &str, mut args: impl Iterator<Item = String>) -> Result<Option<GetArgs>, String> {
    let mut out = GetArgs::default();
    let mut options_end = false;
    while let Some(arg) = args.next() {
        if options_end || !arg.starts_with('-') {
            link(&mut out.url, arg)?;
            continue;
        }
        if arg == "--" {
            options_end = true;
            continue;
        }
        let (written, attached) = split(&arg);
        let known = Known::find(written)
            // `-output` is no file called `utput`.
            .filter(|_| !is_long_with_one_dash(&arg))
            .ok_or_else(|| unknown_option(&arg, command))?;
        if !known.goes_with(command) {
            return Err(format!("`{written}` goes only with `amd get`"));
        }
        let value = match (known.needs, attached) {
            (None, None) => String::new(),
            (None, Some(_)) => return Err(format!("`{written}` takes no value")),
            (Some(_), Some(value)) => value.to_owned(),
            (Some(what), None) => match args.next() {
                Some(next) if is_option(&next) => {
                    let next = split(&next).0;
                    return Err(format!(
                        "`{written}` needs {what}, and `{next}` is an option"
                    ));
                }
                next => next.unwrap_or_default(),
            },
        };
        if let Some(what) = known.needs
            && value.is_empty()
        {
            return Err(format!("`{written}` needs {what}"));
        }
        match known.name {
            Name::Output => out.output = Some(value.into()),
            Name::Force => out.force = true,
            Name::Dir => out.dir = Some(value.into()),
            Name::Format => out.format = Some(selector(value)?),
            Name::Items => out.items = Some(Items::parse(&value)?),
            Name::Connections => out.connections = Some(connections(&value)?),
            Name::Limit => {
                out.limit = Some(parse_rate(&value).ok_or(format!(
                    "`{value}` isn't a speed like 500K or 2M (at least 1 byte per second)"
                ))?);
            }
            Name::Header => out.headers.push(header(&value)?),
            Name::Verbose => out.verbose = true,
            Name::Help => return Ok(None),
        }
    }
    if out.url.is_empty() {
        return Err(format!("`amd {command}` needs a URL"));
    }
    Ok(Some(out))
}

/// An option as it is written, and what is attached to it.
fn split(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--") {
        return match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
    }
    match arg.char_indices().nth(2) {
        Some((end, _)) => {
            let (name, value) = arg.split_at(end);
            (name, Some(value.strip_prefix('=').unwrap_or(value)))
        }
        None => (arg, None),
    }
}

/// Whether this can only be meant as an option, where a value belongs. A name
/// may begin with a dash: `-o -v2.zip`.
fn is_option(arg: &str) -> bool {
    let written = match arg.starts_with("--") {
        true => split(arg).0,
        false => arg,
    };
    written == "--" || Known::find(written).is_some()
}

fn is_long_with_one_dash(arg: &str) -> bool {
    let written = arg.split_once('=').map_or(arg, |(name, _)| name);
    !arg.starts_with("--") && written.len() > 2 && Known::find(&format!("-{written}")).is_some()
}

fn selector(text: String) -> Result<String, String> {
    match Selector::parse(&text) {
        Ok(_) => Ok(text),
        Err(e) => {
            let at = text.get(..e.at).unwrap_or(&text).chars().count() + 1;
            let why = e.message;
            Err(format!(
                "invalid format selector `{text}`: {why} (at character {at})"
            ))
        }
    }
}

fn connections(text: &str) -> Result<usize, String> {
    let n: usize = text
        .parse()
        .map_err(|_| format!("`{text}` isn't a number of connections"))?;
    if !(1..=MAX_CONNECTIONS).contains(&n) {
        return Err(format!(
            "connections must be between 1 and {MAX_CONNECTIONS}"
        ));
    }
    Ok(n)
}

/// Takes `arg`, which belongs to no option, as the link.
fn link(url: &mut String, arg: String) -> Result<(), String> {
    if !url.is_empty() {
        return Err("only one link can be given; \
                    a value with a space in it needs quotes around it"
            .into());
    }
    *url = arg;
    Ok(())
}

/// Names the option without what may be attached to it, as in
/// `--cookie=...` or `-bCookie: ...`, and the one that was meant, maybe.
fn unknown_option(arg: &str, command: &str) -> String {
    let end = if arg.starts_with("--") || is_long_with_one_dash(arg) {
        arg.find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
    } else {
        arg.char_indices().nth(2).map(|(at, _)| at)
    };
    let written = &arg[..end.unwrap_or(arg.len())];
    // `--header:Cookie`, say.
    if Known::find(written).is_some() {
        return format!("`{written}` needs a space or `=` before its value");
    }
    match nearest(written, command) {
        Some(known) => format!("unknown option `{written}`; did you mean `{known}`?"),
        None => format!("unknown option `{written}`"),
    }
}

/// The option of this command that looks most like what was typed. `None`:
/// none does.
fn nearest(written: &str, command: &str) -> Option<&'static str> {
    let of_command = || OPTIONS.iter().filter(|known| known.goes_with(command));
    let name = written.trim_start_matches('-');
    if name.chars().count() == 1 {
        let short = of_command().filter_map(|known| known.short);
        let mut long = of_command().map(|known| known.long);
        return short
            .into_iter()
            .find(|short| short.eq_ignore_ascii_case(written))
            .or_else(|| long.find(|long| long[2..].starts_with(name)));
    }
    let by_likeness = of_command().map(|known| {
        let long = &known.long[2..];
        let steps = match long.starts_with(name) {
            true => 0,
            false => steps_between(name, long),
        };
        (steps, known.long)
    });
    let (steps, long) = by_likeness.min_by_key(|(steps, _)| *steps)?;
    // More than that, and it is another word.
    (steps <= 2 && steps * 2 < name.len()).then_some(long)
}

/// How many letters have to be put in, left out or replaced to make one of
/// the other.
fn steps_between(one: &str, other: &str) -> usize {
    // For the letters of `one` so far, and the first so many of `other`.
    let mut row: Vec<usize> = (0..=other.len()).collect();
    for (n, a) in one.bytes().enumerate() {
        let mut before = std::mem::replace(&mut row[0], n + 1);
        for (at, b) in other.bytes().enumerate() {
            let replaced = before + usize::from(a != b);
            before = row[at + 1];
            row[at + 1] = replaced.min(before + 1).min(row[at] + 1);
        }
    }
    row[other.len()]
}

/// Reads the value of `-H`, and refuses one that HTTP has no way to send
/// (RFC 9110, sections 5.1 and 5.5), which is a typing mistake.
fn header(text: &str) -> Result<(String, String), String> {
    let in_name = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let (name, value) = text
        .split_once(':')
        .map(|(name, value)| (name.trim(), value.trim()))
        .filter(|(name, _)| !name.is_empty() && name.bytes().all(in_name))
        .ok_or("the value of `-H` must look like 'Name: value'")?;
    if value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
        return Err(format!("the value of the header `{name}` isn't valid"));
    }
    Ok((name.to_owned(), value.to_owned()))
}

/// `500`, `500K`, `2M`, `1.5MB`, `1G` → bytes per second (binary units).
/// `None` for anything under 1 byte per second: the core reads 0 as "no
/// limit", the opposite of what was asked.
pub(crate) fn parse_rate(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_uppercase();
    let s = s.strip_suffix("/S").unwrap_or(&s);
    let s = s.strip_suffix('B').unwrap_or(s);
    let (num, mult) = match s.chars().last()? {
        'K' => (&s[..s.len() - 1], 1024.0),
        'M' => (&s[..s.len() - 1], 1024.0 * 1024.0),
        'G' => (&s[..s.len() - 1], 1024.0 * 1024.0 * 1024.0),
        _ => (s, 1.0),
    };
    let n: f64 = num.trim().parse().ok()?;
    let rate = n * mult;
    (rate.is_finite() && rate >= 1.0).then_some(rate as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stop::Stop;

    fn p(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn get_with_options() {
        let Command::Get(g) = p(&[
            "get",
            "https://x.test/a",
            "-c",
            "4",
            "--limit",
            "2M",
            "-H",
            "Referer: https://x.test",
            "-d",
            "/tmp",
            "-f",
            "ba",
        ])
        .unwrap() else {
            panic!()
        };
        assert_eq!(g.url, "https://x.test/a");
        assert_eq!(g.connections, Some(4));
        assert_eq!(g.limit, Some(2 * 1024 * 1024));
        assert_eq!(g.headers, vec![("Referer".into(), "https://x.test".into())]);
        assert_eq!(g.dir, Some("/tmp".into()));
        assert_eq!(g.format, Some("ba".into()));
        assert!(!g.force);
    }

    #[test]
    fn several_items_go_into_a_folder() {
        let items = |args: &[&str]| match p(&[&["get", "u"], args].concat()) {
            Ok(Command::Get(g)) => Ok(g.items.map(|items| items.to_string())),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e),
        };
        assert_eq!(items(&[]), Ok(None));
        assert_eq!(items(&["--items", "4,1-2"]), Ok(Some("1-2,4".into())));
        assert_eq!(
            items(&["--items", "all", "-d", "x"]),
            Ok(Some("all".into()))
        );
        assert_eq!(items(&["--items", "4", "-o", "x"]), Ok(Some("4".into())));
        assert!(items(&["--items"]).is_err());
        assert!(items(&["--items", "4-"]).is_err());
        for several in ["1,3", "1-2", "all"] {
            let e = items(&["-o", "x", "--items", several]).unwrap_err();
            assert!(e.contains("--output") && e.contains("--dir"), "{e}");
        }
    }

    #[test]
    fn headers_may_hold_what_http_can_send() {
        let Ok(Command::Get(g)) = p(&["get", "u", "-H", "x_a.b: é\t=:;", "-H", "Empty:"]) else {
            panic!()
        };
        let headers: Vec<(&str, &str)> = g
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(headers, [("x_a.b", "é\t=:;"), ("Empty", "")]);
    }

    #[test]
    fn info_takes_headers_too() {
        let Ok(Command::Info(i)) = p(&["info", "-H", "Cookie: a=b", "u", "--header", "X: y"])
        else {
            panic!()
        };
        let want = [("Cookie", "a=b"), ("X", "y")].map(|(k, v)| (k.into(), v.into()));
        assert_eq!((i.url.as_str(), i.headers), ("u", want.into()));
    }

    #[test]
    fn an_error_repeats_nothing_that_may_be_a_secret() {
        for args in [
            // Quotes forgotten.
            &["get", "-H", "Cookie:", "s=t0psecret", "https://x.test/"][..],
            &["get", "u", "Bearer", "t0psecret"],
            &["info", "u", "https://a:t0psecret@x.test/"],
            // The colon forgotten, or the name.
            &["get", "u", "-H", "Authorization Bearer t0psecret"],
            &["info", "u", "-H", "s=t0psecret; at=12:30"],
            &["get", "u", "-H", "Cookie: t0psecret\n"],
            &["get", "u", "-H", "Cookie: s=t0p\u{7}t0psecret"],
            // Written as other tools want it.
            &["get", "u", "--header:Cookie: s=t0psecret"],
            &["info", "u", "-HCookie s=t0psecret"],
            &["info", "u", "--header=Authorization t0psecret"],
            &["get", "u", "-header=Cookie: s=t0psecret"],
            &["get", "u", "--cookie=t0psecret"],
            &["get", "u", "-bt0psecret"],
            &["get", "u", "--verbose=t0psecret"],
            &["get", "u", "-vt0psecret"],
            &["get", "u", "-o", "--header=Cookie: t0psecret"],
            // The command forgotten.
            &["https://a:t0psecret@x.test/"],
            &["s=t0psecret"],
        ] {
            if let Err(e) = p(args) {
                assert!(!e.contains("t0p"), "{args:?}: {e}");
            } else {
                // Trimmed like any other value.
                assert_eq!(args[3], "Cookie: t0psecret\n");
            }
        }
    }

    #[test]
    fn options_are_taken_as_people_write_them() {
        let get = |args: &[&str]| match p(&[&["get"], args].concat()) {
            Ok(Command::Get(args)) => args,
            other => panic!("{args:?}: {other:?}"),
        };
        let plain = || GetArgs {
            url: "u".into(),
            ..GetArgs::default()
        };
        let output = |name: &str| GetArgs {
            output: Some(name.into()),
            ..plain()
        };
        let items = |text: &str| GetArgs {
            items: Some(Items::parse(text).unwrap()),
            ..plain()
        };
        let connections = |n| GetArgs {
            connections: Some(n),
            ..plain()
        };
        let referer = || GetArgs {
            headers: vec![("Referer".into(), "https://x.test/?a=b".into())],
            ..plain()
        };
        for (args, want) in [
            (&["u", "--output", "file"][..], output("file")),
            (&["u", "--output=file"], output("file")),
            (&["--output=file", "u"], output("file")),
            (&["u", "-o", "file"], output("file")),
            (&["u", "-ofile"], output("file")),
            (&["u", "-o=file"], output("file")),
            // Only the first `=` is not part of the value.
            (&["u", "--output=a=b"], output("a=b")),
            (&["u", "-o==b"], output("=b")),
            // Names may begin with a dash, and look like an option.
            (&["u", "-o", "-v2.zip"], output("-v2.zip")),
            (&["u", "--output=--force"], output("--force")),
            (&["u", "-o--force"], output("--force")),
            (&["u", "-oé"], output("é")),
            (&["u", "--items", "1-3"], items("1-3")),
            (&["u", "--items=1-3"], items("1-3")),
            (&["u", "-c", "8"], connections(8)),
            (&["u", "-c8"], connections(8)),
            (&["u", "-c=8"], connections(8)),
            (&["u", "--connections=8"], connections(8)),
            (&["u", "-HReferer: https://x.test/?a=b"], referer()),
            (&["u", "--header=Referer: https://x.test/?a=b"], referer()),
            // Behind `--` nothing is an option.
            (&["--", "u"], plain()),
            (&["-c8", "--", "u"], connections(8)),
            (&["u", "--"], plain()),
        ] {
            assert_eq!(get(args), want, "{args:?}");
        }
        assert_eq!(get(&["--", "-u"]).url, "-u");
        assert_eq!(get(&["--", "--force"]).url, "--force");
        assert_eq!(get(&["--", "--"]).url, "--");
        assert_eq!(get(&["u", "-l2M"]).limit, Some(2 << 20));
        assert_eq!(
            get(&["u", "-f=b[res<=?720]"]).format.unwrap(),
            "b[res<=?720]"
        );
        assert_eq!(get(&["u", "-d/tmp"]).dir, Some("/tmp".into()));
        let Ok(Command::Info(info)) = p(&["info", "-HX: y", "--", "-u"]) else {
            panic!()
        };
        assert_eq!(info.url, "-u");
        assert_eq!(info.headers, [("X".into(), "y".into())]);
    }

    #[test]
    fn an_option_says_what_it_needs() {
        for (args, want) in [
            (
                &["get", "u", "--output"][..],
                "`--output` needs the name of a file",
            ),
            (
                &["get", "u", "--output="],
                "`--output` needs the name of a file",
            ),
            (
                &["get", "u", "--output", ""],
                "`--output` needs the name of a file",
            ),
            (&["get", "u", "-o"], "`-o` needs the name of a file"),
            (&["get", "u", "-o="], "`-o` needs the name of a file"),
            (
                &["get", "u", "--dir="],
                "`--dir` needs the name of a folder",
            ),
            (
                &["get", "u", "--items="],
                "`--items` needs the numbers of items",
            ),
            (&["get", "u", "-c"], "`-c` needs a number"),
            (&["get", "u", "--limit="], "`--limit` needs a speed"),
            (&["get", "u", "-f", ""], "`-f` needs a format"),
            (
                &["info", "u", "-H"],
                "`-H` needs a value like 'Name: value'",
            ),
            (
                &["get", "u", "-o", "--force"],
                "`-o` needs the name of a file, and `--force` is an option",
            ),
            (
                &["get", "u", "-d", "--items=1"],
                "`-d` needs the name of a folder, and `--items` is an option",
            ),
            (
                &["get", "-o", "--", "u"],
                "`-o` needs the name of a file, and `--` is an option",
            ),
            (&["get", "u", "--force=yes"], "`--force` takes no value"),
            (&["get", "u", "-vv"], "`-v` takes no value"),
            (
                &["info", "u", "--items=1"],
                "`--items` goes only with `amd get`",
            ),
            (&["info", "u", "-ofile"], "`-o` goes only with `amd get`"),
            (&["get", "--"], "`amd get` needs a URL"),
            (&["info", "--"], "`amd info` needs a URL"),
        ] {
            assert_eq!(p(args), Err(want.into()), "{args:?}");
        }
    }

    #[test]
    fn an_unknown_option_names_the_nearest() {
        for (typed, near) in [
            ("--ouput", "--output"),
            ("--outptu=x", "--output"),
            ("--out", "--output"),
            ("--Output", "--output"),
            ("--item=1-3", "--items"),
            ("--itmes", "--items"),
            ("--limti", "--limit"),
            ("--dri", ""),
            ("--dirr", "--dir"),
            ("--connection", "--connections"),
            ("--headers", "--header"),
            // It would be a file called `utput`.
            ("-output", "--output"),
            ("-items=1-3", "--items"),
            ("-O", "-o"),
            ("-Cx", "-c"),
            ("-i", "--items"),
            ("-x", ""),
            ("-é", ""),
            ("-", ""),
            ("--cookie", ""),
            ("--bogus", ""),
            ("--é", ""),
            ("---", ""),
        ] {
            let error = p(&["get", "u", typed]).unwrap_err();
            let written = match typed {
                "--é" => "--",
                "-Cx" => "-C",
                _ => typed.split('=').next().unwrap(),
            };
            let want = match near {
                "" => format!("unknown option `{written}`"),
                near => format!("unknown option `{written}`; did you mean `{near}`?"),
            };
            assert_eq!(error, want, "{typed}");
        }
        let error = p(&["info", "u", "--itens"]).unwrap_err();
        assert_eq!(error, "unknown option `--itens`", "it is none of `info`");
        let error = p(&["get", "u", "--header:Cookie: a"]).unwrap_err();
        assert_eq!(error, "`--header` needs a space or `=` before its value");
    }

    #[test]
    fn the_help_says_what_the_code_does() {
        let default = format!("(default {}:", allmedia_core::DEFAULT_FORMAT);
        assert!(USAGE.contains(&default));
        let connections = allmedia_core::Settings::default().connections;
        let connections = format!("1 to {MAX_CONNECTIONS} (default {connections})");
        assert!(USAGE.contains(&connections));
        assert!(USAGE.contains("e.g. 500K, 2M, 1.5MB "));
        for rate in ["500K", "2M", "1.5MB"] {
            assert!(parse_rate(rate).is_some());
        }
        assert_eq!(parse_rate("1K"), Some(1024));
        assert!(USAGE.contains(": 1,3-5 for example, or all."));

        // The options it lists are the ones there are, but for the one that
        // shows it, and each goes with the command and the kind of value that
        // it says.
        let (get, both) = USAGE.split_once("OPTIONS OF GET AND INFO:").unwrap();
        let (_, get) = get.split_once("GET OPTIONS:").unwrap();
        let (both, _) = both.split_once("Without --output").unwrap();
        let options = |text: &str| -> Vec<(String, bool)> {
            let is_option = |line: &&str| line.trim_start().starts_with('-');
            let lines = text.lines().filter(is_option);
            let names = lines.flat_map(|line| {
                let line = line.trim_start().split("  ").next().unwrap();
                let takes_value = line.contains('<');
                let words = line.split([' ', ',']).filter(|word| word.starts_with('-'));
                words.map(move |word| (word.to_owned(), takes_value))
            });
            names.collect()
        };
        let names = |options: &[(String, bool)]| -> Vec<String> {
            options.iter().map(|(name, _)| name.clone()).collect()
        };
        let (get, both) = (options(get), options(both));
        let known = |of_get| -> Vec<&str> {
            let is_listed = |known: &&Known| known.of_get == of_get && known.name != Name::Help;
            let known = OPTIONS.iter().filter(is_listed);
            known
                .flat_map(|known| known.short.into_iter().chain([known.long]))
                .collect()
        };
        assert_eq!(names(&get), known(true));
        assert_eq!(names(&both), known(false));
        for (command, name, takes_value) in get
            .iter()
            .map(|(name, takes_value)| ("get", name, takes_value))
            .chain(both.iter().flat_map(|(name, takes_value)| {
                [("get", name, takes_value), ("info", name, takes_value)]
            }))
        {
            let with = |more: &[&str]| p(&[&[command, "u", name], more].concat());
            let value = match name.as_str() {
                "-H" | "--header" => "K: V",
                "-f" | "--format" => "ba",
                "-l" | "--limit" => "2M",
                _ => "3",
            };
            match name.as_str() {
                "--force" => assert!(with(&["-o", "x"]).is_ok()),
                _ if *takes_value => {
                    assert!(with(&[value]).is_ok(), "{command} {name}");
                    assert!(with(&[]).is_err(), "{command} {name}");
                }
                _ => assert!(with(&[]).is_ok(), "{command} {name}"),
            }
        }
        for (name, takes_value) in &get {
            let value: &[&str] = if *takes_value { &["3"] } else { &[] };
            assert!(
                p(&[&["info", "u", name], value].concat()).is_err(),
                "{name}"
            );
        }

        let (_, codes) = USAGE.split_once("EXIT CODES:\n").unwrap();
        let codes: Vec<u8> = codes
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_whitespace().next()?.parse().ok())
            .collect();
        let stops = [Stop::failed(""), Stop::usage(""), Stop::Interrupted];
        assert_eq!(codes[0], 0);
        assert_eq!(codes[1..], stops.map(|stop| stop.code()));
    }

    #[test]
    fn a_bad_selector_is_called_that_once() {
        let error = |selector| p(&["get", "u", "-f", selector]).unwrap_err();
        assert_eq!(
            error("[[["),
            "invalid format selector `[[[`: expected a format (at character 1)"
        );
        // Characters are counted, not bytes.
        let words = error("b[ext=é]+");
        assert!(words.ends_with(" (at character 10)"), "{words}");
    }

    #[test]
    fn errors() {
        assert_eq!(p(&["fetch", "u"]), Err("unknown command `fetch`".into()));
        assert!(p(&["get"]).is_err());
        assert!(p(&["get", "u", "-c", "0"]).is_err());
        assert!(p(&["get", "u", "-c", "33"]).is_err());
        assert!(p(&["get", "u", "-o", "a", "-d", "b"]).is_err());
        assert!(p(&["get", "u", "--bogus"]).is_err());
        assert!(p(&["get", "u", "v"]).is_err());
        assert!(p(&["get", "u", "-f"]).is_err());
        assert!(p(&["get", "u", "-f", "b[height"]).is_err());
        assert!(p(&["get", "u", "-o", ""]).is_err());
        assert!(p(&["get", "u", "-d", ""]).is_err());
        assert!(p(&["get", "u", "--force"]).is_err(), "needs --output");
        assert!(p(&["get", "u", "-l", "0.0001K"]).is_err());
        for header in ["Bad Name: x", ": x", "Näme: x", "X: a\nb", "no colon"] {
            for command in ["get", "info"] {
                assert!(p(&[command, "u", "-H", header]).is_err(), "{header:?}");
            }
        }
        assert!(p(&["info"]).is_err());
        assert!(p(&["info", "u", "v"]).is_err());
        assert!(p(&["info", "--bogus"]).is_err());
        assert!(p(&["frobnicate"]).is_err());
    }

    #[test]
    fn help_and_version() {
        assert_eq!(p(&[]), Ok(Command::Help));
        assert_eq!(p(&["--help"]), Ok(Command::Help));
        assert_eq!(p(&["get", "--help"]), Ok(Command::Help));
        assert_eq!(p(&["get", "u", "-h"]), Ok(Command::Help));
        assert_eq!(p(&["info", "--help"]), Ok(Command::Help));
        assert_eq!(p(&["info", "u", "-h"]), Ok(Command::Help));
        assert_eq!(p(&["-V"]), Ok(Command::Version));
    }

    #[test]
    fn the_help_says_what_becomes_of_a_torrent() {
        let (_, torrents) = USAGE.split_once("\nTORRENTS:\n").unwrap();
        let (torrents, _) = torrents.split_once("\n\n").unwrap();
        let words = torrents.replace('\n', " ");
        for said in [
            "amd get takes a magnet link, a .torrent file or a link to one.",
            "All the files of the torrent are downloaded",
            "nothing is sent any more.",
        ] {
            assert!(words.contains(said), "{words}");
        }
    }

    #[test]
    fn verbose_goes_with_both_commands() {
        for (args, want) in [
            (&["info", "u"][..], false),
            (&["info", "-v", "u"], true),
            (&["info", "u", "--verbose"], true),
        ] {
            let want = InfoArgs {
                url: "u".into(),
                verbose: want,
                ..InfoArgs::default()
            };
            assert_eq!(p(args), Ok(Command::Info(want)));
        }
        for (args, want) in [(&["get", "u"][..], false), (&["get", "-v", "u"], true)] {
            let Ok(Command::Get(g)) = p(args) else {
                panic!("{args:?}")
            };
            assert_eq!(g.verbose, want);
        }
    }

    #[test]
    fn rates() {
        assert_eq!(parse_rate("500"), Some(500));
        assert_eq!(parse_rate("500K"), Some(512_000));
        assert_eq!(parse_rate("2m"), Some(2 * 1024 * 1024));
        assert_eq!(parse_rate("1.5MB"), Some(1_572_864));
        assert_eq!(parse_rate("1G/s"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_rate("0"), None);
        assert_eq!(parse_rate("0.0001K"), None);
        assert_eq!(parse_rate("0.9"), None);
        assert_eq!(parse_rate("1"), Some(1));
        assert_eq!(parse_rate("fast"), None);
    }
}
