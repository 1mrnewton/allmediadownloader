//! Choosing where a download is saved.

use std::{
    io,
    path::{Path, PathBuf},
};

use allmedia_engine::{ReserveError, numbered, reserve, sanitize_filename, without_number};
use allmedia_extract::{Extractor, Generic, types::MediaInfo};
use allmedia_store::JobId;
use percent_encoding::percent_decode_str;

/// `<dest>.amdpart`: partial data while downloading.
pub(crate) fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".amdpart");
    p.into()
}

/// `.amd-<job>` beside `dest`: the folder for the parts of a download that is
/// made of several. It is named after the job, so a download that is renamed
/// or numbered can never get another's.
pub(crate) fn work_path(dest: &Path, id: JobId) -> PathBuf {
    dest.with_file_name(format!("{WORK}{id}"))
}

const WORK: &str = ".amd-";

/// `path` in words for the user, who knows nothing of a [`work_path`]: for all
/// that is in one, the folder that the download itself goes to.
pub(crate) fn as_user_sees(path: &Path) -> &Path {
    let is_work = |path: &&Path| {
        let name = path.file_name().and_then(|name| name.to_str());
        let id = name.and_then(|name| name.strip_prefix(WORK));
        id.is_some_and(|id| id.parse::<JobId>().is_ok())
    };
    (path.ancestors().find(is_work).and_then(Path::parent)).unwrap_or(path)
}

/// Where a download's file goes. The name is the download's own: its partial
/// file is there, made for it with [`reserve`], also for a download that has
/// its data in a work folder. So no other download gets the name, in this
/// process or in another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) dest: PathBuf,
    /// A file that is there is to be replaced once the new one is complete.
    pub(crate) replace: bool,
}

/// The first of `names` that is good for a file, made safe.
pub(crate) fn first_good(names: impl IntoIterator<Item = String>) -> String {
    (names.into_iter())
        .map(|name| sanitize_filename(&name))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "download".into())
}

/// Reserves `dir/name`, or `dir/name (1).ext`, `(2)`, … if that is taken: by
/// a file, by a download that is under way, or by another job (`taken`).
///
/// With `replace` a file at `dir/name` does not take it. A numbered name is
/// not the one that was asked for, so there a file always stays.
pub(crate) fn reserve_dest(
    dir: &Path,
    name: &str,
    taken: &[&Path],
    replace: bool,
) -> io::Result<Place> {
    let first = dir.join(name);
    if claim(&first, taken, replace)? {
        return Ok(Place {
            dest: first,
            replace,
        });
    }
    let mut n = 1u32;
    loop {
        let dest = dir.join(numbered(name, n));
        if claim(&dest, taken, false)? {
            let replace = false;
            return Ok(Place { dest, replace });
        }
        n += 1;
    }
}

/// Reserves another name for a download whose place `old` has been taken
/// since it was given one: `x (2).ext` for `x (1).ext`, when that has its
/// number because `x.ext` is taken too.
pub(crate) fn next_dest(old: &Path, taken: &[&Path]) -> io::Result<Place> {
    let dir = old.parent().unwrap_or(Path::new(""));
    let name = old.file_name().unwrap_or_default().to_string_lossy();
    let whole = without_number(&name).filter(|whole| {
        let whole = dir.join(whole);
        exists(&whole) || exists(&part_path(&whole)) || taken.contains(&whole.as_path())
    });
    // Whatever has the name now may be gone again in a moment. It was there.
    let taken: Vec<&Path> = taken.iter().copied().chain([old]).collect();
    reserve_dest(dir, whole.as_deref().unwrap_or(&name), &taken, false)
}

/// Reserves `dest` once more for the download that had it before and gave it
/// back. `false`: another download has it now.
pub(crate) fn reserve_again(dest: &Path) -> io::Result<bool> {
    match reserve(part_path(dest)) {
        Ok(part) => {
            part.keep();
            Ok(true)
        }
        Err(ReserveError::Taken) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Reserves `dest` if it is free.
fn claim(dest: &Path, taken: &[&Path], replace: bool) -> io::Result<bool> {
    // A folder is not replaced by a file.
    let is_free = || !exists(dest) || (replace && !dest.is_dir());
    if taken.contains(&dest) || !is_free() {
        return Ok(false);
    }
    match reserve(part_path(dest)) {
        // Looked at again, now that nobody else can finish a download here:
        // one may have done so since the first look, and then its partial
        // file was gone.
        Ok(part) if is_free() => {
            part.keep();
            Ok(true)
        }
        Ok(_) | Err(ReserveError::Taken) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Whether anything has this name. A link that leads nowhere is something
/// too.
fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Whether there is an empty file at `path`.
pub(crate) fn is_empty_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
}

/// What a file named after `title` is called, without its extension. A title
/// can end in a dot or in several, and the extension brings one of its own.
/// Empty if the title has nothing that a filename can hold.
pub(crate) fn stem_from_title(title: &str) -> String {
    sanitize_filename(title)
}

/// What a file named after `title` is called, if it is to have the extension
/// `ext`. A title that ends in that already, in any letter case, gets no
/// second one. `None` if the title has nothing else that a filename can hold.
pub(crate) fn name_from_title(title: &str, ext: &str) -> Option<String> {
    let stem = stem_from_title(title);
    let stem = match stem.rsplit_once('.') {
        Some((stem, end)) if end.eq_ignore_ascii_case(ext) => stem_from_title(stem),
        // All that is left of `.mp4`. The word alone is a title.
        None if stem.eq_ignore_ascii_case(ext) && title.trim_start().starts_with('.') => {
            return None;
        }
        _ => stem,
    };
    (!stem.is_empty()).then(|| format!("{stem}.{ext}"))
}

/// What the file of `info` is called, if it is to have the extension `ext`:
/// by its title. If that says nothing, by the site and what that calls it, or
/// by the end of the link of a page that belongs to no site we know.
pub(crate) fn name_of_media(info: &MediaInfo, ext: &str) -> String {
    let nameless = || {
        if info.extractor != Generic.id() && !info.id.is_empty() {
            return format!("{} {}", info.extractor, info.id);
        }
        match name_from_path(&info.webpage_url) {
            // Without the ending of the page's file.
            Some(name) => match name.rsplit_once('.') {
                Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
                _ => name,
            },
            None => name_from_url(info.webpage_url.as_str()),
        }
    };
    name_from_title(&info.title, ext).unwrap_or_else(|| format!("{}.{ext}", nameless()))
}

/// Something readable for a job whose filename isn't known yet: the last
/// part of the link's path, else the host.
///
/// Never the link itself. It can hold a login or a token, and a name is
/// shown, printed and copied where nobody expects one.
pub(crate) fn name_from_url(url: &str) -> String {
    let url = allmedia_net::Url::parse(url).ok();
    (url.as_ref())
        .and_then(|url| name_from_path(url).or_else(|| Some(url.host_str()?.to_owned())))
        // No link that is downloaded gets here. A record can hold anything.
        .unwrap_or_else(|| "download".to_owned())
}

/// The last part of the path of `url`, if it has one.
///
/// It is only shown, and no file is named after it. Decoding can bring out
/// a slash or a control character all the same (`..%2F..%2Fx`), and a UI may
/// treat a name as a path or print it to a terminal, so it goes through the
/// rules for filenames here. It is also the name the file gets if the server
/// has no better one.
pub(crate) fn name_from_path(url: &allmedia_net::Url) -> Option<String> {
    let last = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    let text = percent_decode_str(last).decode_utf8_lossy();
    Some(sanitize_filename(&text)).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder, deleted at the end, also when the test fails.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("amd-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn is_reserved(&self, name: &str) -> bool {
            is_empty_file(&part_path(&self.0.join(name)))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn numbering_skips_files_and_other_jobs() {
        let folder = Folder::new("naming");
        let dir = folder.0.as_path();
        std::fs::write(dir.join("a.zip"), b"").unwrap();
        let of_a_job = dir.join("a (1).zip");
        // Frees the name again, so that each case stands alone.
        let name = |place: io::Result<Place>| {
            let place = place.unwrap();
            let name = place.dest.file_name().unwrap().to_str().unwrap().to_owned();
            assert!(folder.is_reserved(&name), "{name}");
            assert!(!place.replace);
            std::fs::remove_file(part_path(&place.dest)).unwrap();
            name
        };
        let first = |name: &str, taken: &[&Path]| reserve_dest(dir, name, taken, false);

        assert_eq!(name(first("a.zip", &[&of_a_job])), "a (2).zip");
        assert_eq!(name(first("b.zip", &[])), "b.zip");
        assert_eq!(name(first("README", &[])), "README");

        // One that has a number gets the next, not a second one.
        let next = |old: &str, taken: &[&Path]| next_dest(&dir.join(old), taken);
        assert_eq!(name(next("a (1).zip", &[])), "a (2).zip");
        assert_eq!(name(next("a.zip", &[&of_a_job])), "a (2).zip");
        assert_eq!(name(next("b.zip", &[])), "b (1).zip");
        // Unless the number is part of its name.
        assert_eq!(name(next("Part (3).zip", &[])), "Part (3) (1).zip");
        assert_eq!(name(next("a (x).zip", &[])), "a (x) (1).zip");
    }

    #[test]
    fn a_number_goes_before_both_endings_of_a_packed_archive() {
        let folder = Folder::new("packed");
        let dir = folder.0.as_path();
        let place = |name: &str| {
            let place = reserve_dest(dir, name, &[], false).unwrap();
            place.dest.file_name().unwrap().to_str().unwrap().to_owned()
        };
        for (name, second, third) in [
            ("same.tar.gz", "same (1).tar.gz", "same (2).tar.gz"),
            ("SAME.b.TAR.Br", "SAME.b (1).TAR.Br", "SAME.b (2).TAR.Br"),
            ("a.b.zip", "a.b (1).zip", "a.b (2).zip"),
        ] {
            assert_eq!([place(name), place(name)], [name, second]);
            // Its place is taken since, so it gets the next number.
            let next = next_dest(&dir.join(second), &[]).unwrap();
            assert_eq!(next.dest, dir.join(third));
        }

        // A name that has no room for a number loses the end of its stem, and
        // there is room for the partial file's ending.
        let long = format!("{}.tar.gz", "a".repeat(233));
        let with = |n: u32| format!("{} ({n}).tar.gz", "a".repeat(229));
        assert_eq!([place(&long), place(&long)], [long.clone(), with(1)]);
        assert_eq!([long.len(), with(1).len()], [240, 240]);
        let next = next_dest(&dir.join(with(1)), &[]).unwrap();
        assert_eq!(next.dest, dir.join(with(2)));
    }

    #[test]
    fn a_name_is_given_out_once() {
        let folder = Folder::new("once");
        let dir = folder.0.as_path();
        let place = || reserve_dest(dir, "a.zip", &[], false).unwrap().dest;
        let mut got: Vec<PathBuf> = std::thread::scope(|scope| {
            let all: Vec<_> = (0..8).map(|_| scope.spawn(place)).collect();
            all.into_iter().map(|one| one.join().unwrap()).collect()
        });
        got.sort();
        got.dedup();
        assert_eq!(got.len(), 8);
        assert!(got.contains(&dir.join("a.zip")) && got.contains(&dir.join("a (7).zip")));

        assert!(!reserve_again(&dir.join("a.zip")).unwrap());
        std::fs::remove_file(part_path(&dir.join("a.zip"))).unwrap();
        assert!(reserve_again(&dir.join("a.zip")).unwrap());
        assert!(folder.is_reserved("a.zip"));
    }

    #[test]
    fn only_the_name_that_was_asked_for_is_replaced() {
        let folder = Folder::new("replace");
        let dir = folder.0.as_path();
        for name in ["a.zip", "a (1).zip"] {
            std::fs::write(dir.join(name), b"old").unwrap();
        }
        std::fs::create_dir(dir.join("b.zip")).unwrap();
        let place = |name: &str| {
            let place = reserve_dest(dir, name, &[], true).unwrap();
            let name = place.dest.file_name().unwrap().to_str().unwrap();
            (name.to_owned(), place.replace)
        };
        assert_eq!(place("a.zip"), ("a.zip".into(), true));
        assert_eq!(std::fs::read(dir.join("a.zip")).unwrap(), b"old");
        // Another download is about to put its file there.
        assert_eq!(place("a.zip"), ("a (2).zip".into(), false));
        assert_eq!(place("b.zip"), ("b (1).zip".into(), false), "a folder");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_nowhere_has_its_name() {
        let folder = Folder::new("link");
        let dir = folder.0.as_path();
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("a.zip")).unwrap();
        let got = reserve_dest(dir, "a.zip", &[], false).unwrap();
        assert_eq!(got.dest, dir.join("a (1).zip"));
    }

    #[test]
    fn a_title_leaves_the_dot_to_the_extension() {
        for (title, stem) in [
            ("That small heart attack.", "That small heart attack"),
            ("Wait...", "Wait"),
            (" Wait . . ", "Wait"),
            // The dot is behind a mark that isn't seen and that no name keeps.
            ("Wait.\u{200F}", "Wait"),
            ("Mr. Smith, vol. 2", "Mr. Smith, vol. 2"),
            ("Version 1.0", "Version 1.0"),
            ("...", ""),
            ("", ""),
        ] {
            assert_eq!(stem_from_title(title), stem, "{title:?}");
        }
    }

    #[test]
    fn a_title_with_the_extension_gets_no_second_one() {
        for (title, name) in [
            ("clip.mp4", Some("clip.mp4")),
            ("clip.MP4", Some("clip.mp4")),
            ("clip.mp4.", Some("clip.mp4")),
            ("Wait....mp4", Some("Wait.mp4")),
            ("clip.mov", Some("clip.mov.mp4")),
            ("All about mp4", Some("All about mp4.mp4")),
            ("MP4", Some("MP4.mp4")),
            ("...", None),
            (" . ", None),
            ("", None),
            (".mp4", None),
            (" ... .MP4", None),
        ] {
            assert_eq!(name_from_title(title, "mp4").as_deref(), name, "{title:?}");
        }
    }

    #[test]
    fn media_without_a_title_is_called_by_where_it_is_from() {
        let name = |site: &str, id: &str, title: &str, link: &str| {
            let link = allmedia_net::Url::parse(link).unwrap();
            let info = allmedia_extract::util::new_media(site, id, title, link, Vec::new());
            name_of_media(&info, "mp4")
        };
        let (site, page) = ("https://site.test/watch?v=a1", "https://x.test/a/film.html");
        for title in ["", "...", " . ", ".mp4"] {
            assert_eq!(name("site", "a1", title, site), "site a1.mp4", "{title:?}");
            // An id can be anything, and the name goes through the rules for
            // filenames before there is a file.
            assert_eq!(name("site", "", title, site), "watch.mp4", "{title:?}");
            assert_eq!(name("generic", "7", title, page), "film.mp4", "{title:?}");
            let host = name("generic", "7", title, "https://x.test/?token=tok3n");
            assert_eq!(host, "x.test.mp4", "{title:?}");
        }
        assert_eq!(name("site", "a1", "Film", site), "Film.mp4");
    }

    #[test]
    fn readable_names() {
        assert_eq!(name_from_url("https://x.test/dir/file.iso?x=1"), "file.iso");
        assert_eq!(
            name_from_url("https://x.test/A%20long%20title.mp4"),
            "A long title.mp4"
        );
        assert_eq!(
            name_from_url("https://x.test/%E2%82%AC%20rates.pdf"),
            "€ rates.pdf"
        );
        // Not an escape, and not UTF-8.
        assert_eq!(name_from_url("https://x.test/100%.txt"), "100%.txt");
        assert_eq!(name_from_url("https://x.test/a%FFb.txt"), "a\u{fffd}b.txt");
    }

    #[test]
    fn a_decoded_name_is_never_a_path() {
        assert_eq!(
            name_from_url("https://x.test/..%2F..%2Fetc%2Fpasswd"),
            "_.._etc_passwd"
        );
        assert_eq!(
            name_from_url("https://x.test/a%5Cb%00c%1B%0A.txt"),
            "a_b_c__.txt"
        );
        // Nothing is left of it: the host says more.
        assert_eq!(name_from_url("https://x.test/%20"), "x.test");
    }

    #[test]
    fn a_name_never_holds_the_rest_of_the_link() {
        for (link, name) in [
            // Without a path.
            ("https://x.test", "x.test"),
            ("https://x.test/", "x.test"),
            ("https://x.test///", "x.test"),
            ("https://x.test:8443/", "x.test"),
            ("http://127.0.0.1:8080/", "127.0.0.1"),
            ("http://[::1]:8080/", "[::1]"),
            // With a login.
            ("https://bob:hunter2@x.test/", "x.test"),
            ("https://bob:hunter2@x.test/a.zip", "a.zip"),
            ("https://tok3n@x.test", "x.test"),
            // With a query or a fragment.
            ("https://x.test/?token=tok3n", "x.test"),
            ("https://x.test?file=/a/b.zip", "x.test"),
            ("https://x.test/#tok3n", "x.test"),
            ("https://x.test/a.zip?token=tok3n#tok3n", "a.zip"),
            ("https://x.test/dir/?token=tok3n", "dir"),
            (
                "https://bob:hunter2@x.test:8443/?token=tok3n#frag",
                "x.test",
            ),
            // Nothing a download is added with, but a record can hold it.
            ("bob:hunter2", "download"),
            ("//x.test/?token=tok3n", "download"),
            ("", "download"),
        ] {
            assert_eq!(name_from_url(link), name, "{link}");
        }
    }
}
