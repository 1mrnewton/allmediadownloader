//! Hand-written argument parsing. The CLI is small enough that `clap` would
//! cost more (build time, binary size, dependencies) than it saves.

use std::path::PathBuf;

pub(crate) const USAGE: &str = "\
amd: All Media Downloader

USAGE:
    amd get <URL> [OPTIONS]     Download a file (resumes automatically)
    amd info <URL>              Show the formats on a page, or a file's size and name
    amd --help | --version

GET OPTIONS:
    -o, --output <FILE>         Save to this exact path
    -d, --dir <DIR>             Save into this folder, with the server's filename
    -c, --connections <N>       Connections per file (default 8)
    -l, --limit <RATE>          Speed limit, e.g. 500K, 2M, 1.5MB (per second)
    -H, --header <'K: V'>       Extra request header (repeatable)

Press Ctrl-C to pause. Run the same command again to resume.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Get(GetArgs),
    Info { url: String },
    Help,
    Version,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GetArgs {
    pub(crate) url: String,
    pub(crate) output: Option<PathBuf>,
    pub(crate) dir: Option<PathBuf>,
    pub(crate) connections: Option<usize>,
    pub(crate) limit: Option<u64>,
    pub(crate) headers: Vec<(String, String)>,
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
            let url = args.next().ok_or("`amd info` needs a URL")?;
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument `{extra}`"));
            }
            Ok(Command::Info { url })
        }
        "get" => parse_get(args).map(Command::Get),
        other => Err(format!("unknown command `{other}`")),
    }
}

fn parse_get(mut args: impl Iterator<Item = String>) -> Result<GetArgs, String> {
    let mut out = GetArgs::default();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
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
                out.limit =
                    Some(parse_rate(&v).ok_or(format!("`{v}` isn't a speed like 500K or 2M"))?);
            }
            "-H" | "--header" => {
                let v = value(&arg)?;
                let (k, val) = v
                    .split_once(':')
                    .ok_or(format!("header `{v}` must look like 'Name: value'"))?;
                out.headers
                    .push((k.trim().to_owned(), val.trim().to_owned()));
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
    Ok(out)
}

/// `500`, `500K`, `2M`, `1.5MB`, `1G` → bytes per second (binary units).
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
    (n.is_finite() && n > 0.0).then_some((n * mult) as u64)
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
        ])
        .unwrap() else {
            panic!()
        };
        assert_eq!(g.url, "https://x.test/a");
        assert_eq!(g.connections, Some(4));
        assert_eq!(g.limit, Some(2 * 1024 * 1024));
        assert_eq!(g.headers, vec![("Referer".into(), "https://x.test".into())]);
        assert_eq!(g.dir, Some("/tmp".into()));
    }

    #[test]
    fn errors() {
        assert!(p(&["get"]).is_err());
        assert!(p(&["get", "u", "-c", "0"]).is_err());
        assert!(p(&["get", "u", "-o", "a", "-d", "b"]).is_err());
        assert!(p(&["get", "u", "--bogus"]).is_err());
        assert!(p(&["get", "u", "v"]).is_err());
        assert!(p(&["frobnicate"]).is_err());
    }

    #[test]
    fn help_and_version() {
        assert_eq!(p(&[]), Ok(Command::Help));
        assert_eq!(p(&["--help"]), Ok(Command::Help));
        assert_eq!(p(&["-V"]), Ok(Command::Version));
        assert_eq!(p(&["info", "u"]), Ok(Command::Info { url: "u".into() }));
    }

    #[test]
    fn rates() {
        assert_eq!(parse_rate("500"), Some(500));
        assert_eq!(parse_rate("500K"), Some(512_000));
        assert_eq!(parse_rate("2m"), Some(2 * 1024 * 1024));
        assert_eq!(parse_rate("1.5MB"), Some(1_572_864));
        assert_eq!(parse_rate("1G/s"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_rate("0"), None);
        assert_eq!(parse_rate("fast"), None);
    }
}
