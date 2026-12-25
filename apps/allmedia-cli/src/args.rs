//! Hand-written argument parsing. The CLI is small enough that `clap` would
//! cost more (build time, binary size, dependencies) than it saves.

use std::path::PathBuf;

pub(crate) const USAGE: &str = "\
amd: All Media Downloader

USAGE:
    amd get <URL> [OPTIONS]     Download a file, or the video or audio on a page
    amd info <URL>              Show the formats on a page, or a file's size and name
    amd --help | --version

GET OPTIONS:
    -o, --output <FILE>         Save to this exact path
        --force                 With --output: replace the file if it exists
    -d, --dir <DIR>             Save into this folder, named after the media's
                                title or the server's filename
    -f, --format <SELECTOR>     Which format of a page's media to download
                                (default b/ba: the best single file with video
                                and sound, else the best audio)
    -c, --connections <N>       Connections per file (default 8)
    -l, --limit <RATE>          Speed limit, e.g. 500K, 2M, 1.5MB (per second)
    -H, --header <'K: V'>       Extra request header (repeatable)

OPTIONS OF GET AND INFO:
    -v, --verbose               Show the log while the command runs, in more detail

Without --output or --dir, files are saved in the folder that
ALLMEDIA_DOWNLOAD_DIR names, else in the current folder.

FORMAT EXAMPLES:
    -f 'b[res<=?720]'           The best single file up to 720p
    -f 'b[ext=webm]/b'          WebM if there is one, else the best
    -f ba                       Audio only
    -f <ID>                     The format with this id in `amd info`

Press Ctrl-C to pause. Run the same command again to resume.

EXIT CODES:
    0      Done. For `get`: every file asked for is complete
    1      It failed
    2      The command is wrong: an unknown option, say, or no link
    130    Stopped with Ctrl-C, so the file is not complete

What happened, and why a download failed, is in the log file. It holds no
logins, no header values and no queries of links. At 1 MiB it is renamed to
amd.log.1 and a new one starts; if several commands do that at the same
moment, all that was in it can be lost. ALLMEDIA_LOG sets how much is written:
error, warn, info (the default) or debug.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Get(GetArgs),
    Info { url: String, verbose: bool },
    Help,
    Version,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GetArgs {
    pub(crate) url: String,
    pub(crate) output: Option<PathBuf>,
    /// Replace the file at `output`.
    pub(crate) force: bool,
    pub(crate) dir: Option<PathBuf>,
    /// A format selector, as typed.
    pub(crate) format: Option<String>,
    pub(crate) connections: Option<usize>,
    pub(crate) limit: Option<u64>,
    pub(crate) headers: Vec<(String, String)>,
    /// Copy the log to standard error, with more in it.
    pub(crate) verbose: bool,
}

pub(crate) fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let Some(cmd) = args.next() else {
        return Ok(Command::Help);
    };
    match cmd.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" => Ok(Command::Version),
        "info" => {
            let mut url = None;
            let mut verbose = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Command::Help),
                    "-v" | "--verbose" => verbose = true,
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown option `{flag}`"));
                    }
                    extra if url.is_some() => {
                        return Err(format!("unexpected argument `{extra}`"));
                    }
                    _ => url = Some(arg),
                }
            }
            let url = url.ok_or("`amd info` needs a URL")?;
            Ok(Command::Info { url, verbose })
        }
        "get" => parse_get(args),
        other => Err(format!("unknown command `{other}`")),
    }
}

fn parse_get(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut out = GetArgs::default();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--force" => out.force = true,
            "-v" | "--verbose" => out.verbose = true,
            "-f" | "--format" => out.format = Some(value(&arg)?),
            "-o" | "--output" => out.output = Some(value(&arg)?.into()),
            "-d" | "--dir" => out.dir = Some(value(&arg)?.into()),
            "-c" | "--connections" => {
                let v = value(&arg)?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("`{v}` isn't a number of connections"))?;
                if !(1..=32).contains(&n) {
                    return Err("connections must be between 1 and 32".into());
                }
                out.connections = Some(n);
            }
            "-l" | "--limit" => {
                let v = value(&arg)?;
                out.limit = Some(parse_rate(&v).ok_or(format!(
                    "`{v}` isn't a speed like 500K or 2M (at least 1 byte per second)"
                ))?);
            }
            "-H" | "--header" => {
                let v = value(&arg)?;
                let (k, val) = v
                    .split_once(':')
                    .ok_or(format!("header `{v}` must look like 'Name: value'"))?;
                let (k, val) = (k.trim(), val.trim());
                check_header(k, val)?;
                out.headers.push((k.to_owned(), val.to_owned()));
            }
            flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`")),
            url if out.url.is_empty() => out.url = url.to_owned(),
            extra => return Err(format!("unexpected argument `{extra}`")),
        }
    }
    if out.url.is_empty() {
        return Err("`amd get` needs a URL".into());
    }
    if out.output.is_some() && out.dir.is_some() {
        return Err("use either --output or --dir, not both".into());
    }
    if out.force && out.output.is_none() {
        return Err("--force only goes with --output".into());
    }
    Ok(Command::Get(out))
}

/// Refuses a header that HTTP has no way to send (RFC 9110, sections 5.1 and
/// 5.5), which is a typing mistake.
fn check_header(name: &str, value: &str) -> Result<(), String> {
    let in_name = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    if name.is_empty() || !name.bytes().all(in_name) {
        return Err(format!("`{name}` isn't a valid header name"));
    }
    if value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
        return Err(format!("the value of the header `{name}` isn't valid"));
    }
    Ok(())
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
    fn errors() {
        assert!(p(&["get"]).is_err());
        assert!(p(&["get", "u", "-c", "0"]).is_err());
        assert!(p(&["get", "u", "-o", "a", "-d", "b"]).is_err());
        assert!(p(&["get", "u", "--bogus"]).is_err());
        assert!(p(&["get", "u", "v"]).is_err());
        assert!(p(&["get", "u", "-f"]).is_err());
        assert!(p(&["get", "u", "--force"]).is_err(), "needs --output");
        assert!(p(&["get", "u", "-l", "0.0001K"]).is_err());
        for header in ["Bad Name: x", ": x", "Näme: x", "X: a\nb", "no colon"] {
            assert!(p(&["get", "u", "-H", header]).is_err(), "{header:?}");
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
            let url = "u".into();
            assert_eq!(p(args), Ok(Command::Info { url, verbose: want }));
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
