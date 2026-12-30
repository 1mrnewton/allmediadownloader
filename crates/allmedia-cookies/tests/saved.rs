//! The jar on the disk: its form, who can read it, and what a crash does.

#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use allmedia_cookies::{CookieJar, Error, Source};
use common::{NOW, at, cookies, header, jar, now};

/// A folder of the test's own, gone when the test is over.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("allmedia-cookies-{}-{name}", std::process::id());
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn jar(&self) -> PathBuf {
        self.0.join("cookies.json")
    }

    /// The names of the files in it.
    fn files(&self) -> Vec<String> {
        let mut files: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        files
    }

    /// Makes the files that never took the jar's place an hour old. Their
    /// age is in their name: `cookies.json.<process>-<nanoseconds>.new`.
    fn an_hour_passes(&self) {
        for file in self.files() {
            let Some((process, nanos)) = file
                .strip_suffix(".new")
                .and_then(|name| name.split_once('-'))
            else {
                continue;
            };
            let nanos = nanos.parse::<u64>().unwrap() - 3_600_000_000_000;
            let older = self.0.join(format!("{process}-{nanos}.new"));
            fs::rename(self.0.join(&file), older).unwrap();
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const COOKIES: &str = "
    #HttpOnly_.example.com TRUE / TRUE 1893456000 sid made-up-1
    www.example.com FALSE /a FALSE 0 theme \"dark\\\"
    example.com FALSE / FALSE 0 word \u{e9}t\u{e9}
    127.0.0.1 FALSE / FALSE 0 empty";

#[test]
fn a_jar_comes_back_as_it_was() {
    let mut jar = jar(COOKIES);
    let later = cookies(".example.com TRUE / FALSE 0 later 1").remove(0);
    jar.add(later, at(NOW + 60)).unwrap();

    let read = CookieJar::from_bytes(&jar.to_bytes()).unwrap();
    assert_eq!(read.sites(), jar.sites());
    assert_eq!(read.to_bytes(), jar.to_bytes());
    for link in [
        "https://www.example.com/a",
        "http://example.com/",
        "http://127.0.0.1/",
    ] {
        assert!(!header(&jar, link).is_empty());
        assert_eq!(header(&read, link), header(&jar, link));
        let link = common::url(link);
        assert_eq!(
            read.cookies_for(&link, now()),
            jar.cookies_for(&link, now())
        );
    }
}

/// The form of version 1. If this fails, saved jars can't be read any more:
/// either keep reading them, or make it version 2.
#[test]
fn the_form_stays() {
    let one = jar("#HttpOnly_.example.com TRUE / TRUE 1893456000 sid made-up-1
        www.example.com FALSE /a FALSE 0 theme dark");
    let form = r#"{"version":1,"cookies":[{"name":"sid","value":"made-up-1","domain":"example.com","host_only":false,"path":"/","secure":true,"http_only":true,"expires":1893456000000,"added":1798195200000},{"name":"theme","value":"dark","domain":"www.example.com","host_only":true,"path":"/a","secure":false,"http_only":false,"added":1798195200000}]}"#;
    assert_eq!(String::from_utf8(one.to_bytes()).unwrap(), form);
    assert_eq!(
        CookieJar::from_bytes(form.as_bytes()).unwrap().to_bytes(),
        one.to_bytes()
    );

    let empty = r#"{"version":1,"cookies":[]}"#;
    assert_eq!(CookieJar::new().to_bytes(), empty.as_bytes());
}

#[test]
fn where_cookies_came_from_is_saved() {
    let form = |source: &str| {
        format!(
            r#"{{"version":1,"cookies":[{{"name":"n","value":"v","domain":"example.com","host_only":true,"path":"/","secure":false,"http_only":false,"added":1,"source":"{source}"}}]}}"#
        )
    };
    for (name, source) in [
        ("cookies.txt", Source::CookiesTxt),
        ("extension", Source::Extension),
    ] {
        let jar = CookieJar::from_bytes(form(name).as_bytes()).unwrap();
        assert_eq!(jar.sites()[0].source, Some(source));
        assert_eq!(jar.to_bytes(), form(name).as_bytes());
    }
    // One of a newer version.
    let jar = CookieJar::from_bytes(form("a phone").as_bytes()).unwrap();
    assert_eq!(jar.sites()[0].source, None);
}

#[test]
fn a_newer_form_is_left_alone() {
    let newer = CookieJar::from_bytes(br#"{"version":2,"cookies":{"else":"where"}}"#);
    assert!(matches!(newer, Err(Error::Newer { version: 2 })));
    // A field more is not a newer form.
    let more = br#"{"version":1,"from":"a","cookies":[{"name":"n","value":"v","from":"b",
        "domain":"example.com","host_only":true,"path":"/","secure":false,"http_only":false,
        "added":1}]}"#;
    assert_eq!(CookieJar::from_bytes(more).unwrap().len(), 1);
}

#[test]
fn a_damaged_jar_is_an_error_and_no_empty_jar() {
    let whole = jar(COOKIES).to_bytes();
    for bytes in [
        &b""[..],
        b"{}",
        b"[]",
        b"null",
        &whole[..whole.len() - 1],
        b"\0\0\0",
    ] {
        assert!(matches!(CookieJar::from_bytes(bytes), Err(Error::Damaged)));
    }
}

/// Somebody may have written to the file, or the rules became stricter.
#[test]
fn what_would_not_be_let_in_does_not_come_back() {
    let jar = jar("
        example.com FALSE / FALSE 0 a one
        example.com FALSE / FALSE 0 b two
        example.com FALSE / FALSE 0 c three");
    let text = String::from_utf8(jar.to_bytes()).unwrap();
    let text = text.replace("two", "two\\r\\nX-Header: 1");
    let read = CookieJar::from_bytes(text.as_bytes()).unwrap();
    assert_eq!(header(&read, "http://example.com/"), "a=one; c=three");

    let text = text.replace("\"domain\":\"example.com\"", "\"domain\":\"com\"");
    assert!(CookieJar::from_bytes(text.as_bytes()).unwrap().is_empty());
}

#[test]
fn a_jar_is_saved_and_loaded() {
    let folder = Folder::new("saved");
    let path = folder.jar();
    // Never saved.
    assert!(CookieJar::load(&path).unwrap().is_empty());

    let mut jar = jar(COOKIES);
    jar.save(&path).unwrap();
    assert_eq!(CookieJar::load(&path).unwrap().to_bytes(), jar.to_bytes());

    // Over the old one, and with nothing beside it.
    jar.remove_site("example.com");
    jar.save(&path).unwrap();
    assert_eq!(CookieJar::load(&path).unwrap().to_bytes(), jar.to_bytes());
    assert_eq!(folder.files(), ["cookies.json"]);
    assert!(!fs::read_to_string(&path).unwrap().contains("made-up"));
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_it() {
    use std::os::unix::fs::PermissionsExt;

    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let folder = Folder::new("mode");
    let path = folder.jar();
    jar(COOKIES).save(&path).unwrap();
    assert_eq!(mode(&path), 0o600);
    // Also where the old file was open to everybody.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    jar(COOKIES).save(&path).unwrap();
    assert_eq!(mode(&path), 0o600);
}

#[test]
fn a_jar_that_cannot_be_saved_leaves_the_old_one() {
    let folder = Folder::new("fails");
    // A folder with something in it stands where the file goes.
    let path = folder.jar();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("a"), "a").unwrap();
    assert!(matches!(jar(COOKIES).save(&path), Err(Error::Io(_))));
    assert_eq!(folder.files(), ["cookies.json"]);

    let nowhere = folder.0.join("not-there").join("cookies.json");
    assert!(matches!(jar(COOKIES).save(&nowhere), Err(Error::Io(_))));
    assert!(matches!(
        jar(COOKIES).save(Path::new("/")),
        Err(Error::Io(_))
    ));
}

/// How long the test below waits for the process it starts, and how long that
/// one runs if nobody ends it.
const LIMIT: Duration = Duration::from_secs(60);

/// Saves two jars in turn until it is killed. Only the test below runs it.
///
/// If that test is killed itself, nobody is left to end this. So it ends when
/// its input does, which that test holds open, and at the latest after
/// `LIMIT`.
#[test]
#[ignore = "run by a_process_killed_while_it_saves_leaves_a_whole_jar"]
fn saves_until_it_is_killed() {
    let Some(path) = std::env::var_os("ALLMEDIA_COOKIES_TEST_JAR") else {
        return;
    };
    let start = Instant::now();
    let input = thread::spawn(|| io::copy(&mut io::stdin(), &mut io::sink()));
    let (one, other) = two_jars();
    while !input.is_finished() && start.elapsed() < LIMIT {
        one.save(Path::new(&path)).unwrap();
        other.save(Path::new(&path)).unwrap();
    }
}

/// Large enough that writing them takes a while.
fn two_jars() -> (CookieJar, CookieJar) {
    let of = |value: &str| {
        let mut lines = String::new();
        for number in 0..500 {
            let value = value.repeat(2000);
            lines.push_str(&format!(".example.com TRUE / FALSE 0 n{number} {value}\n"));
        }
        jar(&lines)
    };
    (of("a"), of("b"))
}

#[test]
fn a_process_killed_while_it_saves_leaves_a_whole_jar() {
    let folder = Folder::new("killed");
    let path = folder.jar();
    let (one, other) = two_jars();
    let whole = [one.to_bytes(), other.to_bytes()];

    let mut left_behind = 0;
    for round in 0..20 {
        // Clears away what the round before left, once it is certain that
        // nobody is writing it any more.
        folder.an_hour_passes();
        one.save(&path).unwrap();
        assert_eq!(folder.files(), ["cookies.json"]);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "saves_until_it_is_killed", "--ignored"])
            .env("ALLMEDIA_COOKIES_TEST_JAR", &path)
            // Closed when this process ends, however it does.
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        // Not before the new file is there beside the old one.
        let start = Instant::now();
        while folder.files().len() == 1 {
            assert!(start.elapsed() < LIMIT, "it never saved");
            assert!(child.try_wait().unwrap().is_none(), "it ended by itself");
        }
        thread::sleep(Duration::from_micros(300 * round));
        child.kill().unwrap();
        child.wait().unwrap();
        left_behind += folder.files().len() - 1;
        assert!(whole.contains(&fs::read(&path).unwrap()), "round {round}");
    }
    // It was hit between the first byte and the rename at least once.
    assert!(left_behind > 0);
    // At a start nobody has to wait for that.
    let jar = fs::read(&path).unwrap();
    CookieJar::remove_leftovers(&path);
    assert_eq!(folder.files(), ["cookies.json"]);
    assert_eq!(fs::read(&path).unwrap(), jar);
}

/// Nobody is told to try again, nobody's cookies are mixed with another's,
/// and the last one wins.
#[test]
fn four_that_save_at_once_all_succeed() {
    let folder = Folder::new("at-once");
    let path = folder.jar();
    let jars = ["one", "two", "three", "four"]
        .map(|value| jar(&format!(".example.com TRUE / FALSE 0 sid {value}")));
    let whole = jars.each_ref().map(CookieJar::to_bytes);
    thread::scope(|scope| {
        for jar in &jars {
            scope.spawn(|| {
                for _ in 0..50 {
                    jar.save(&path).unwrap();
                    let read = CookieJar::load(&path).unwrap();
                    assert!(whole.contains(&read.to_bytes()));
                }
            });
        }
    });
    jars[2].save(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), whole[2]);
    assert_eq!(folder.files(), ["cookies.json"]);
}
