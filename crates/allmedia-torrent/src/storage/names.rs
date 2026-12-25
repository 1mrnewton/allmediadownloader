//! Finds two files of a torrent that a disk would take for one.

use std::path::Component;

use icu_normalizer::DecomposingNormalizerBorrowed;

use super::Error;
use crate::Info;
use crate::metainfo::PathTree;

/// Refuses a torrent if two of its files would end in the same place, or a
/// file where another needs a folder, on a disk that is not particular about
/// letter case or about how a text is spelled in Unicode.
///
/// That is what macOS and Windows use as a rule. The answer is the same on
/// every system, as with [`Info::safe_path`]: which files a torrent gives
/// must not depend on the disk it lands on.
pub(super) fn check(info: &Info) -> Result<(), Error> {
    let mut tree = PathTree::new();
    for file in 0..info.files().len() {
        let Some(path) = info.safe_path(file) else {
            continue;
        };
        let parts: Vec<String> = path
            .components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(fold(&name.to_string_lossy())),
                _ => None,
            })
            .collect();
        if !tree.add_file(&parts) {
            return Err(Error::SamePlace { file, path });
        }
    }
    Ok(())
}

/// A form of `name` that is the same for all names a disk may take for it.
fn fold(name: &str) -> String {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let folded: String = nfd.normalize(name).chars().flat_map(fold_char).collect();
    nfd.normalize(&folded).into_owned()
}

/// Folds the case of one character: to lower case, to upper case and to
/// lower case again, so that letters with two small forms (`σ` and `ς`, `s`
/// and `ſ`) or with a longer capital form (`ß`, `SS`) meet.
fn fold_char(character: char) -> impl Iterator<Item = char> {
    // The one letter that has to stay out: `I` is the capital of both the
    // Turkish `ı` and of `i`, which are different letters to a disk.
    let is_dotless = character == 'ı';
    let kept = is_dotless.then_some(character);
    let folded = (!is_dotless).then(|| {
        character
            .to_lowercase()
            .flat_map(char::to_uppercase)
            .flat_map(char::to_lowercase)
    });
    kept.into_iter().chain(folded.into_iter().flatten())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::bencode::Item;

    fn same(one: &str, other: &str) -> bool {
        fold(one) == fold(other)
    }

    // What a case-insensitive APFS volume does with these names, and with
    // 36 000 other single characters, was compared with `fold` once: the
    // same names meet in both.
    #[test]
    fn names_that_are_one_on_a_disk() {
        assert!(same("README.txt", "readme.TXT"));
        // One character or a letter and an accent.
        assert!(same("caf\u{e9}", "cafe\u{301}"));
        assert!(same("CAF\u{c9}", "cafe\u{301}"));
        // Two accents in either order.
        assert!(same("a\u{323}\u{302}", "a\u{302}\u{323}"));
        // The Kelvin sign, the final sigma, the long s.
        assert!(same("\u{212a}", "k"));
        assert!(same("ΟΔΟΣ", "οδος"));
        assert!(same("ſ", "S"));
        // Letters that become two.
        assert!(same("straße", "STRASSE"));
        assert!(same("ẞ", "ß"));
        assert!(same("ﬁn", "FIN"));
        // Hangul as a syllable or as letters.
        assert!(same("\u{ac00}", "\u{1100}\u{1161}"));
    }

    #[test]
    fn names_that_stay_apart() {
        for (one, other) in [
            ("a", "b"),
            ("e", "é"),
            ("ı", "i"),
            ("①", "1"),
            ("a", "ａ"),
            ("ab", "a\u{200d}b"),
            ("Ж", "ж\u{306}"),
        ] {
            assert!(!same(one, other), "{one:?} {other:?}");
        }
    }

    /// Checks a torrent named `t` with a file of one byte at each path.
    fn check_paths(paths: &[&[&str]]) -> Result<(), Error> {
        let files = paths.iter().map(|path| {
            Item::dict([
                ("length", Item::from(1)),
                (
                    "path",
                    Item::list(path.iter().map(|part| Item::from(*part))),
                ),
            ])
        });
        let info = Item::dict([
            ("name", Item::from("t")),
            ("piece length", Item::from(16_384)),
            ("pieces", Item::from(vec![0; 20])),
            ("files", Item::list(files)),
        ]);
        check(&Info::from_bytes(&info.encode()).unwrap())
    }

    #[test]
    fn whole_paths_are_compared() {
        assert!(check_paths(&[&["a", "x"], &["b", "X"], &["c"]]).is_ok());
        // One folder on some disks and two on others: no file is lost.
        assert!(check_paths(&[&["a", "x"], &["A", "y"]]).is_ok());
        for (paths, wrong) in [
            (&[&["a", "x"][..], &["A", "X"]][..], 1),
            (&[&["b"], &["a"], &["A", "x"]], 2),
            (&[&["a", "x"], &["b"], &["A"]], 2),
        ] {
            let result = check_paths(paths);
            assert!(
                matches!(&result, Err(Error::SamePlace { file, .. }) if *file == wrong),
                "{result:?}"
            );
        }
    }
}
