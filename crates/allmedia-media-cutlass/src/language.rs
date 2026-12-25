//! A track's language, from the tag the pipeline carries to the code an MP4
//! file stores.
//!
//! The pipeline names a language as sites do, with a BCP 47 tag: `en`,
//! `pt-BR`, `fil`. An MP4 track header has room for three lower-case
//! letters and expects an ISO 639-2 code there: `eng`, `por`, `fil`.

/// The two-letter codes of the languages sites publish in most, with the
/// three-letter code MP4 uses for each (ISO 639-2, the terminology form).
/// A language that is not here keeps whatever the input file said.
const TWO_LETTER: &[(&str, &str)] = &[
    ("af", "afr"),
    ("am", "amh"),
    ("ar", "ara"),
    ("az", "aze"),
    ("be", "bel"),
    ("bg", "bul"),
    ("bn", "ben"),
    ("bs", "bos"),
    ("ca", "cat"),
    ("cs", "ces"),
    ("cy", "cym"),
    ("da", "dan"),
    ("de", "deu"),
    ("el", "ell"),
    ("en", "eng"),
    ("es", "spa"),
    ("et", "est"),
    ("eu", "eus"),
    ("fa", "fas"),
    ("fi", "fin"),
    ("fr", "fra"),
    ("ga", "gle"),
    ("gl", "glg"),
    ("gu", "guj"),
    ("ha", "hau"),
    ("he", "heb"),
    ("hi", "hin"),
    ("hr", "hrv"),
    ("hu", "hun"),
    ("hy", "hye"),
    ("id", "ind"),
    ("ig", "ibo"),
    ("is", "isl"),
    ("it", "ita"),
    ("ja", "jpn"),
    ("ka", "kat"),
    ("kk", "kaz"),
    ("km", "khm"),
    ("kn", "kan"),
    ("ko", "kor"),
    ("lt", "lit"),
    ("lv", "lav"),
    ("mk", "mkd"),
    ("ml", "mal"),
    ("mn", "mon"),
    ("mr", "mar"),
    ("ms", "msa"),
    ("my", "mya"),
    ("nb", "nob"),
    ("ne", "nep"),
    ("nl", "nld"),
    ("no", "nor"),
    ("pa", "pan"),
    ("pl", "pol"),
    ("pt", "por"),
    ("ro", "ron"),
    ("ru", "rus"),
    ("si", "sin"),
    ("sk", "slk"),
    ("sl", "slv"),
    ("so", "som"),
    ("sq", "sqi"),
    ("sr", "srp"),
    ("sv", "swe"),
    ("sw", "swa"),
    ("ta", "tam"),
    ("te", "tel"),
    ("th", "tha"),
    ("tr", "tur"),
    ("uk", "ukr"),
    ("ur", "urd"),
    ("uz", "uzb"),
    ("vi", "vie"),
    ("yo", "yor"),
    ("zh", "zho"),
    ("zu", "zul"),
];

/// The three letters an MP4 track header stores for a BCP 47 tag, or `None`
/// when the tag's language is not one known here.
///
/// Only the first part of the tag counts: the script and the region
/// (`zh-Hant`, `pt-BR`) have no place in the header. A three-letter first
/// part is taken as it is, since BCP 47 uses the ISO 639 code where a
/// language has no two-letter one.
pub(crate) fn code(tag: &str) -> Option<[u8; 3]> {
    let primary = tag.split(['-', '_']).next()?.trim().to_ascii_lowercase();
    let letters = match primary.len() {
        2 => TWO_LETTER
            .iter()
            .find(|(two, _)| *two == primary)
            .map(|(_, three)| *three)?,
        3 => primary.as_str(),
        _ => return None,
    };
    let bytes: [u8; 3] = letters.as_bytes().try_into().ok()?;
    // The header packs each letter into five bits, so nothing else fits.
    bytes.iter().all(u8::is_ascii_lowercase).then_some(bytes)
}

/// The BCP 47 tag for the three letters of an MP4 track header, or `None`
/// when the header names no language (`und`) or holds something else.
pub(crate) fn tag(code: [u8; 3]) -> Option<String> {
    if !code.iter().all(u8::is_ascii_lowercase) || matches!(&code, b"und" | b"mul" | b"zxx") {
        return None;
    }
    let letters = std::str::from_utf8(&code).ok()?;
    // The older, bibliographic codes some writers still use.
    let letters = match letters {
        "ger" => "deu",
        "fre" => "fra",
        "chi" => "zho",
        "dut" => "nld",
        "gre" => "ell",
        "cze" => "ces",
        "rum" => "ron",
        "per" => "fas",
        "slo" => "slk",
        "ice" => "isl",
        "may" => "msa",
        "wel" => "cym",
        "baq" => "eus",
        "arm" => "hye",
        "geo" => "kat",
        "alb" => "sqi",
        "mac" => "mkd",
        "bur" => "mya",
        other => other,
    };
    Some(
        TWO_LETTER
            .iter()
            .find(|(_, three)| *three == letters)
            .map_or(letters, |(two, _)| *two)
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_letter_tags_become_three_letter_codes() {
        assert_eq!(code("en"), Some(*b"eng"));
        assert_eq!(code("fr"), Some(*b"fra"));
        assert_eq!(code("de"), Some(*b"deu"));
        assert_eq!(code("zh"), Some(*b"zho"));
        assert_eq!(code("EN"), Some(*b"eng"));
    }

    #[test]
    fn region_and_script_are_left_out() {
        assert_eq!(code("pt-BR"), Some(*b"por"));
        assert_eq!(code("zh-Hant-TW"), Some(*b"zho"));
        assert_eq!(code("en_US"), Some(*b"eng"));
    }

    #[test]
    fn three_letter_tags_pass_through() {
        assert_eq!(code("fil"), Some(*b"fil"));
        assert_eq!(code("yue-HK"), Some(*b"yue"));
        assert_eq!(code("und"), Some(*b"und"));
    }

    #[test]
    fn what_is_not_a_language_code_is_none() {
        assert_eq!(code(""), None);
        assert_eq!(code("x"), None);
        assert_eq!(code("qq"), None);
        assert_eq!(code("english"), None);
        assert_eq!(code("e1"), None);
        assert_eq!(code("a1b"), None);
        assert_eq!(code("日本語"), None);
    }

    #[test]
    fn a_header_code_becomes_a_tag() {
        assert_eq!(tag(*b"eng").as_deref(), Some("en"));
        assert_eq!(tag(*b"fra").as_deref(), Some("fr"));
        assert_eq!(tag(*b"fre").as_deref(), Some("fr"));
        assert_eq!(tag(*b"ger").as_deref(), Some("de"));
        assert_eq!(tag(*b"fil").as_deref(), Some("fil"));
        assert_eq!(tag(*b"und"), None);
        assert_eq!(tag(*b"mul"), None);
        assert_eq!(tag([0, 0, 0]), None);
        assert_eq!(tag(*b"```"), None);
    }

    #[test]
    fn tags_and_codes_go_both_ways() {
        for (two, three) in TWO_LETTER {
            let bytes: [u8; 3] = three.as_bytes().try_into().expect("three letters");
            assert_eq!(code(two), Some(bytes));
            assert_eq!(tag(bytes).as_deref(), Some(*two));
        }
    }

    #[test]
    fn the_table_is_well_formed() {
        for (two, three) in TWO_LETTER {
            assert_eq!(two.len(), 2, "{two}");
            assert_eq!(three.len(), 3, "{three}");
            assert!(three.bytes().all(|b| b.is_ascii_lowercase()), "{three}");
        }
        let mut sorted: Vec<&str> = TWO_LETTER.iter().map(|(two, _)| *two).collect();
        sorted.dedup();
        assert_eq!(sorted.len(), TWO_LETTER.len(), "a code is listed twice");
        assert!(sorted.is_sorted(), "keep the table in order");
    }
}
