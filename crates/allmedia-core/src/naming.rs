//! Choosing where a download is saved.

use std::path::{Path, PathBuf};

/// `<dest>.amdpart`: partial data while downloading.
pub(crate) fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".amdpart");
    p.into()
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

/// Something readable for a job whose filename isn't known yet.
pub(crate) fn name_from_url(url: &str) -> String {
    allmedia_net::Url::parse(url)
        .ok()
        .and_then(|u| {
            let last = u.path_segments()?.rev().find(|s| !s.is_empty())?.to_owned();
            Some(last)
        })
        .unwrap_or_else(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbering_skips_files_and_other_jobs() {
        let dir = std::env::temp_dir().join(format!("amd-naming-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.zip"), b"").unwrap();
        let reserved = dir.join("a (1).zip");

        let got = unique_dest(&dir, "a.zip", &[reserved.as_path()]);
        assert_eq!(got, dir.join("a (2).zip"));
        assert_eq!(unique_dest(&dir, "b.zip", &[]), dir.join("b.zip"));
        assert_eq!(unique_dest(&dir, "README", &[]), dir.join("README"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readable_names() {
        assert_eq!(name_from_url("https://x.test/dir/file.iso?x=1"), "file.iso");
        assert_eq!(name_from_url("https://x.test/"), "https://x.test/");
    }
}
