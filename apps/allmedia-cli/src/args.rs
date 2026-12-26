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
    amd get <URL> [OPTIONS]     Download a file, or the video or audio on a page
    amd info <URL> [OPTIONS]    Show the formats on a page, the items of a list,
                                or a file's name, size and type
    amd --help | --version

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
    -c, --connections <N>       Connections per file, 1 to 32 (default 8). Many
                                servers allow fewer; then fewer are used
    -l, --limit <RATE>          Speed limit, e.g. 500K, 2M, 1.5MB (per second).
                                As everywhere here, 1K is 1024 bytes

OPTIONS OF GET AND INFO:
    -H, --header <'K: V'>       Extra request header (repeatable)
    -v, --verbose               Show the log while the command runs, in more detail

Without --output or --dir, files are saved in the folder that
ALLMEDIA_DOWNLOAD_DIR names, else in the current folder.

FORMAT EXAMPLES:
    -f 'b[res<=?720]'           The best single file up to 720p
    -f 'b[ext=webm]/b'          WebM if there is one, else the best
    -f ba                       Audio only
    -f <ID>                     The format with this id in `amd info`
    -f '<ID>+ba'                The same with the best sound, if it has none

Press Ctrl-C to pause. Run the same command again to resume. With --items that
also goes for a run in which some items failed: only those are tried again.

EXIT CODES:
    0      Done. For `get`: every file asked for is complete
    1      It failed. With --items: at least one item did
    2      The command is wrong: an unknown option or item, say, or no link
    130    Stopped with Ctrl-C, so not everything is complete

What happened, and why a download failed, is in the log file. It holds no
logins, no header values and no queries of links. At 1 MiB it is renamed to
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

fn parse_info(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut out = InfoArgs::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-v" | "--verbose" => out.verbose = true,
            "-H" | "--header" => out.headers.push(header(args.next())?),
            flag if flag.starts_with('-') => return Err(unknown_option(flag)),
            _ => link(&mut out.url, arg)?,
        }
    }
    if out.url.is_empty() {
        return Err("`amd info` needs a URL".into());
    }
    Ok(Command::Info(out))
}

fn parse_get(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut out = GetArgs::default();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--force" => out.force = true,
            "-v" | "--verbose" => out.verbose = true,
            "-f" | "--format" => {
                let v = value(&arg)?;
                Selector::parse(&v).map_err(|e| {
                    let at = v.get(..e.at).unwrap_or(&v).chars().count() + 1;
                    let why = e.message;
                    format!("invalid format selector `{v}`: {why} (at character {at})")
                })?;
                out.format = Some(v);
            }
            "-o" | "--output" => match value(&arg)? {
                v if v.is_empty() => return Err("--output needs the name of a file".into()),
                v => out.output = Some(v.into()),
            },
            "-d" | "--dir" => match value(&arg)? {
                v if v.is_empty() => return Err("--dir needs the name of a folder".into()),
                v => out.dir = Some(v.into()),
            },
            "--items" => out.items = Some(Items::parse(&value(&arg)?)?),
            "-c" | "--connections" => {
                let v = value(&arg)?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("`{v}` isn't a number of connections"))?;
                if !(1..=MAX_CONNECTIONS).contains(&n) {
                    return Err(format!(
                        "connections must be between 1 and {MAX_CONNECTIONS}"
                    ));
                }
                out.connections = Some(n);
            }
            "-l" | "--limit" => {
                let v = value(&arg)?;
                out.limit = Some(parse_rate(&v).ok_or(format!(
                    "`{v}` isn't a speed like 500K or 2M (at least 1 byte per second)"
                ))?);
            }
            "-H" | "--header" => out.headers.push(header(args.next())?),
            flag if flag.starts_with('-') => return Err(unknown_option(flag)),
            _ => link(&mut out.url, arg)?,
        }
    }
    if out.url.is_empty() {
        return Err("`amd get` needs a URL".into());
    }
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
/// `--header=Cookie: ...` or `-HCookie: ...`.
fn unknown_option(flag: &str) -> String {
    let long = flag.starts_with("--");
    let end = if long {
        flag.find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
    } else {
        flag.char_indices().nth(2).map(|(at, _)| at)
    };
    let name = &flag[..end.unwrap_or(flag.len())];
    if end.is_some() && matches!(name, "--header" | "-H") {
        return format!("`{name}` needs a space before its value");
    }
    format!("unknown option `{name}`")
}

/// Reads the value of `-H`, and refuses one that HTTP has no way to send
/// (RFC 9110, sections 5.1 and 5.5), which is a typing mistake.
fn header(value: Option<String>) -> Result<(String, String), String> {
    let text = value.ok_or("`-H` needs a value")?;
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
            &["get", "u", "--header=Cookie: s=t0psecret"],
            &["info", "u", "-HCookie: s=t0psecret"],
            &["get", "u", "--cookie=t0psecret"],
            &["get", "u", "-bt0psecret"],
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
        let e = p(&["get", "u", "--header=Cookie: a"]).unwrap_err();
        assert_eq!(e, "`--header` needs a space before its value");
        let e = p(&["get", "u", "--cookie=a"]).unwrap_err();
        assert_eq!(e, "unknown option `--cookie`");
        assert_eq!(p(&["info", "-xé"]), Err("unknown option `-x`".into()));
        assert_eq!(p(&["info", "-é"]), Err("unknown option `-é`".into()));
    }

    #[test]
    fn the_help_says_what_the_code_does() {
        let default = format!("(default {}:", allmedia_core::DEFAULT_FORMAT);
        assert!(USAGE.contains(&default));
        let connections = allmedia_core::CoreConfig::new(PathBuf::new()).connections;
        let connections = format!("1 to {MAX_CONNECTIONS} (default {connections})");
        assert!(USAGE.contains(&connections));
        assert!(USAGE.contains("e.g. 500K, 2M, 1.5MB "));
        for rate in ["500K", "2M", "1.5MB"] {
            assert!(parse_rate(rate).is_some());
        }
        assert_eq!(parse_rate("1K"), Some(1024));
        assert!(USAGE.contains(": 1,3-5 for example, or all."));

        // The options it lists are the ones there are, and each goes with the
        // command and the kind of value that it says.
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
        let of_get = "-o --output --force -d --dir -f --format --items -c --connections -l --limit";
        assert_eq!(names(&get).join(" "), of_get);
        assert_eq!(names(&both).join(" "), "-H --header -v --verbose");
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
