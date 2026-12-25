//! Prints which cookies of a `cookies.txt` go with a request for a link: their
//! names, never their values.
//!
//! ```text
//! cargo run -p allmedia-cookies --example cookies-for -- <cookies.txt> <link>
//! ```

use std::{path::Path, process::ExitCode, time::SystemTime};

use allmedia_cookies::{CookieJar, CookieList, Url};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [path, link] = arguments.as_slice() else {
        eprintln!("usage: cookies-for <cookies.txt> <link>");
        return ExitCode::from(2);
    };
    match run(Path::new(path), link) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cookies-for: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(path: &Path, link: &str) -> Result<(), Box<dyn std::error::Error>> {
    let link = Url::parse(link)?;
    let list = CookieList::open_cookies_txt(path)?;
    println!("{} cookies in the file", list.cookies().len());
    if list.refused_count() > 0 {
        println!("{} lines refused:", list.refused_count());
        for refused in list.refused() {
            println!("  {refused}");
        }
    }

    let now = SystemTime::now();
    let mut jar = CookieJar::new();
    for cookie in list.import_for(link.as_str())? {
        jar.add(cookie, now)?;
    }
    println!("{} of them for this site:", jar.len());
    for site in jar.sites() {
        println!("  {}: {}", site.name, site.cookies);
    }
    println!("{} ended", jar.drop_expired(now));

    let cookies = jar.cookies_for(&link, now);
    println!("{} go with a request for the link:", cookies.len());
    for cookie in cookies {
        let hosts = if cookie.host_only() { "" } else { "*." };
        print!(
            "  {}  {hosts}{}{}",
            cookie.name(),
            cookie.domain(),
            cookie.path()
        );
        println!("{}", if cookie.secure() { "  secure" } else { "" });
    }
    Ok(())
}
