//! A track's language: the tag sites use, and the code files hold.
//!
//! The pipeline names a language with a BCP 47 tag: `en`, `pt-BR`, `fil`.
//! MP4, Matroska and MPEG-TS hold an ISO 639-2 code of three letters, and
//! ffmpeg wants it in that form.

/// Two-letter codes and the three-letter code of the same language, for the
/// languages sites publish in. One that is not here is left out of the file
/// and stays what the input said.
const CODES: &str = "\
    af afr  am amh  ar ara  az aze  be bel  bg bul  bn ben  bs bos  ca cat  \
    cs ces  cy cym  da dan  de deu  el ell  en eng  es spa  et est  eu eus  \
    fa fas  fi fin  fr fra  ga gle  gl glg  gu guj  ha hau  he heb  hi hin  \
    hr hrv  hu hun  hy hye  id ind  ig ibo  is isl  it ita  ja jpn  ka kat  \
    kk kaz  km khm  kn kan  ko kor  ky kir  la lat  lb ltz  lo lao  lt lit  \
    lv lav  mk mkd  ml mal  mn mon  mr mar  ms msa  mt mlt  my mya  nb nob  \
    ne nep  nl nld  nn nno  no nor  pa pan  pl pol  ps pus  pt por  ro ron  \
    ru rus  rw kin  sd snd  si sin  sk slk  sl slv  so som  sq sqi  sr srp  \
    sv swe  sw swa  ta tam  te tel  tg tgk  th tha  tk tuk  tr tur  tw twi  \
    uk ukr  ur urd  uz uzb  vi vie  xh xho  yi yid  yo yor  zh zho  zu zul";

/// The older codes some writers still use, and the ones that replaced them.
const OLDER: &str = "\
    alb sqi  arm hye  baq eus  bur mya  chi zho  cze ces  dut nld  fre fra  \
    geo kat  ger deu  gre ell  ice isl  mac mkd  may msa  per fas  rum ron  \
    slo slk  wel cym";

fn pairs(table: &'static str) -> impl Iterator<Item = (&'static str, &'static str)> {
    let mut words = table.split_whitespace();
    std::iter::from_fn(move || Some((words.next()?, words.next()?)))
}

/// The three letters a file holds for a BCP 47 tag, or `None` when the
/// language is not known here. Script and region (`zh-Hant`, `pt-BR`) have
/// no place in the file.
pub(crate) fn code(tag: &str) -> Option<String> {
    let language = tag.split(['-', '_']).next()?.trim().to_ascii_lowercase();
    if !language.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    match language.len() {
        2 => pairs(CODES)
            .find(|(two, _)| *two == language)
            .map(|(_, three)| three.to_owned()),
        // BCP 47 uses the three-letter code where there is no shorter one.
        3 => Some(language),
        _ => None,
    }
}

/// The tag for what a file holds, or `None` when it names no language.
pub(crate) fn tag(code: &str) -> Option<String> {
    let code = code.trim();
    if code.is_empty() || ["und", "mul", "zxx", "mis"].contains(&code) {
        return None;
    }
    let code = pairs(OLDER)
        .find(|(older, _)| *older == code)
        .map_or(code, |(_, newer)| newer);
    let short = pairs(CODES).find(|(_, three)| *three == code);
    Some(short.map_or(code, |(two, _)| two).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_are_whole() {
        for (two, three) in pairs(CODES) {
            assert_eq!((two.len(), three.len()), (2, 3), "{two} {three}");
            assert_eq!(code(two).as_deref(), Some(three));
            assert_eq!(tag(three).as_deref(), Some(two));
        }
        for (older, newer) in pairs(OLDER) {
            assert_eq!((older.len(), newer.len()), (3, 3));
            assert_ne!(tag(older).as_deref(), Some(older));
        }
    }

    #[test]
    fn tags_as_sites_write_them() {
        for (tag, expected) in [
            ("en", Some("eng")),
            ("EN-us", Some("eng")),
            ("pt-BR", Some("por")),
            ("zh_Hant", Some("zho")),
            ("fil", Some("fil")),
            ("xx", None),
            ("", None),
            ("english", None),
            ("e1", None),
            ("=x", None),
        ] {
            assert_eq!(code(tag).as_deref(), expected, "{tag:?}");
        }
    }

    #[test]
    fn codes_as_files_hold_them() {
        assert_eq!(tag("eng").as_deref(), Some("en"));
        assert_eq!(tag("fre").as_deref(), Some("fr"));
        assert_eq!(tag("fil").as_deref(), Some("fil"));
        assert_eq!(tag("en-US").as_deref(), Some("en-US"));
        assert_eq!(tag("und"), None);
        assert_eq!(tag(""), None);
    }
}
