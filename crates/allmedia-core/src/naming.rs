//! Choosing where a download is saved.

use std::path::{Path, PathBuf};

use allmedia_engine::sanitize_filename;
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
    dest.with_file_name(format!(".amd-{id}"))
}

/// `dir/name`, or `dir/name (1).ext`, `(2)`, … if that's taken on disk or by
/// another job (`taken`).
pub(crate) fn unique_dest(dir: &Path, name: &str, taken: &[&Path]) -> PathBuf {
    let free = |p: &Path| !p.exists() && !part_path(p).exists() && !taken.contains(&p);
    let first = dir.join(name);
    if free(&first) {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| free(p))
        .unwrap_or(first)
}

/// Something readable for a job whose filename isn't known yet: the last
/// part of the link's path, else the link itself.
///
/// It is only shown, and no file is named after it. Decoding can bring out
/// a slash or a control character all the same (`..%2F..%2Fx`), and a UI may
/// treat a name as a path or print it to a terminal, so it goes through the
/// rules for filenames here. It is also the name the file gets if the server
/// has no better one.
pub(crate) fn name_from_url(url: &str) -> String {
    allmedia_net::Url::parse(url)
        .ok()
        .and_then(|u| {
            let last = u.path_segments()?.rev().find(|s| !s.is_empty())?;
            let text = percent_decode_str(last).decode_utf8_lossy();
            Some(sanitize_filename(&text)).filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbering_skips_files_and_other_jobs() {
        /// Deleted at the end, also when the test fails.
        struct Folder(PathBuf);
        impl Drop for Folder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let folder =
            Folder(std::env::temp_dir().join(format!("amd-naming-{}", std::process::id())));
        let dir = folder.0.as_path();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("a.zip"), b"").unwrap();
        let reserved = dir.join("a (1).zip");

        let got = unique_dest(dir, "a.zip", &[reserved.as_path()]);
        assert_eq!(got, dir.join("a (2).zip"));
        assert_eq!(unique_dest(dir, "b.zip", &[]), dir.join("b.zip"));
        assert_eq!(unique_dest(dir, "README", &[]), dir.join("README"));
    }

    #[test]
    fn readable_names() {
        assert_eq!(name_from_url("https://x.test/dir/file.iso?x=1"), "file.iso");
        assert_eq!(name_from_url("https://x.test/"), "https://x.test/");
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
        // Nothing is left of it: the link says more.
        let blank = "https://x.test/%20";
        assert_eq!(name_from_url(blank), blank);
    }
}
