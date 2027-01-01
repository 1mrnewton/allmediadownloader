//! What the answers of a server say about the file: whether it is still the
//! one that the download began with, and whether they bring the range that was
//! asked for.

use allmedia_net::{NetResponse, StatusCode, header};
use tracing::info;

use super::{ResumeState, segment::FetchError};
#[cfg(doc)]
use crate::Packing;
use crate::{
    EngineError, ProbeInfo,
    packed::Encoding,
    probe::{content_range_len, content_range_start, content_range_total},
};

/// What identifies the file being downloaded: its size and the validators
/// the server sent with it.
#[derive(Debug, Clone)]
pub(super) struct FileMeta {
    pub(super) total: u64,
    /// `None` also if it turned out to be [`EtagTrust::Useless`].
    pub(super) etag: Option<String>,
    pub(super) last_modified: Option<String>,
    pub(super) trust: EtagTrust,
    /// See [`ProbeInfo::encoding`].
    pub(super) encoding: Option<Encoding>,
    /// See [`ResumeState::partial`].
    pub(super) partial: Option<String>,
}

/// How far another ETag proves that the file is another one.
///
/// Most servers send one ETag for one file. Some make up a new one for every
/// reply, and there it proves nothing. The two are told apart by the first
/// answers of a download. As soon as one repeats the known ETag, the server
/// is of the first kind for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum EtagTrust {
    /// Only one answer has named the ETag so far. `other` is one that a
    /// later answer named instead.
    New { other: Option<String> },
    /// Two answers agreed on it, or there are bytes of the file it names
    /// from before a pause. Another one means another file.
    Proven,
    /// The server sends another one with every reply.
    Useless,
}

/// What [`FileMeta::compare`] finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Compared {
    /// Nothing says that it is another file.
    Same,
    /// The server has another file now; the text says what differs.
    Changed(String),
    /// Another ETag, and it can't be told yet whether that means anything.
    /// The next answer decides: if it has the other ETag again, the file
    /// changed, which the text says.
    Unsure(String),
}

/// The validators of one response, for [`FileMeta::compare`].
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Seen<'a> {
    total: Option<u64>,
    etag: Option<&'a str>,
    last_modified: Option<&'a str>,
    /// The response's `Date`, to recognise a `Last-Modified` that is just
    /// the time of the answer.
    date: Option<&'a str>,
}

impl FileMeta {
    /// The file as the probe saw it. With `resumed`, there are bytes of it
    /// from before a pause: a validator the server didn't repeat this time
    /// is kept, for the checks below and for the next pause.
    pub(super) fn new(total: u64, info: &ProbeInfo, resumed: Option<&ResumeState>) -> Self {
        let saved =
            |pick: fn(&ResumeState) -> &Option<String>| resumed.and_then(|r| pick(r).clone());
        let last_modified = info
            .last_modified
            .clone()
            .or_else(|| saved(|r| &r.last_modified));
        let etag = info.etag.clone().or_else(|| saved(|r| &r.etag));
        let (etag, trust) = match resumed {
            Some(r) if r.etag_varies => (None, EtagTrust::Useless),
            Some(r) if r.etag.is_some() => (etag, EtagTrust::Proven),
            _ => (etag, EtagTrust::New { other: None }),
        };
        Self {
            total,
            etag,
            last_modified,
            trust,
            encoding: info.encoding.clone(),
            partial: None,
        }
    }

    /// Compares a range response with the file this download started with,
    /// and learns from it what the server's ETags are worth. Only what both
    /// sides sent is compared: a missing header proves nothing.
    fn compare(&mut self, seen: Seen<'_>) -> Compared {
        if let Some(total) = seen.total
            && total != self.total
        {
            return Compared::Changed(format!(
                "its size was {} bytes and is now {total}",
                self.total
            ));
        }
        if let (Some(ours), Some(theirs)) = (self.etag.as_deref(), seen.etag) {
            // The ETag is the better validator: when it's there it decides,
            // and the date isn't looked at (mirrors of one file often
            // agree on the ETag but not on the date).
            if same_etag(ours, theirs) {
                self.trust = EtagTrust::Proven;
                return Compared::Same;
            }
            let what = format!("its ETag was {ours} and is now {theirs}");
            let EtagTrust::New { other } = &mut self.trust else {
                return Compared::Changed(what);
            };
            match self.last_modified.as_deref() {
                // A date from before this answer that stayed the same: it is
                // the ETag that means nothing.
                Some(date) if seen.last_modified == Some(date) && seen.date != Some(date) => {}
                _ => match other {
                    // Three answers, three ETags.
                    Some(other) if !same_etag(other, theirs) => {}
                    _ => {
                        *other = Some(theirs.to_owned());
                        return Compared::Unsure(what);
                    }
                },
            }
            info!("server sends another ETag with every reply; going by size and date");
            self.etag = None;
            self.trust = EtagTrust::Useless;
        }
        if let (Some(ours), Some(theirs)) = (self.last_modified.as_deref(), seen.last_modified)
            && ours != theirs
            // Some servers stamp every answer with the current time. Such a
            // date says nothing about the file, so it can't condemn it.
            && seen.date != Some(theirs)
        {
            return Compared::Changed(format!(
                "it was last modified {ours} and is now dated {theirs}"
            ));
        }
        Compared::Same
    }
}

/// The ETag, if it may be sent as `If-Range`: that header needs a strong
/// validator, so a weak ETag (`W/"..."`) doesn't qualify. Neither does
/// `Last-Modified`: with one-second resolution it only counts as strong
/// under conditions a client can't check.
pub(super) fn strong_etag(tag: &str) -> Option<&str> {
    (tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"')).then_some(tag)
}

/// Two ETags name the same content. The weakness prefix is ignored (HTTP's
/// "weak comparison"), because servers add it for reasons that don't change
/// the bytes we get: we always ask for the uncompressed file.
fn same_etag(a: &str, b: &str) -> bool {
    let opaque = |tag: &'_ str| -> String { tag.trim().trim_start_matches("W/").to_owned() };
    opaque(a) == opaque(b)
}

/// What [`check_partial`] looks at in the answer to a range request.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Answer<'a> {
    status: StatusCode,
    content_range: Option<&'a str>,
    /// The length of the body, when the server stated it.
    content_length: Option<u64>,
    etag: Option<&'a str>,
    last_modified: Option<&'a str>,
    date: Option<&'a str>,
    encoding: Option<&'a str>,
}

impl<'a> Answer<'a> {
    pub(super) fn of(res: &'a NetResponse) -> Self {
        let text = |name: header::HeaderName| res.headers().get(name).and_then(|v| v.to_str().ok());
        Self {
            status: res.status(),
            content_range: text(header::CONTENT_RANGE),
            content_length: text(header::CONTENT_LENGTH).and_then(|v| v.trim().parse().ok()),
            etag: text(header::ETAG),
            last_modified: text(header::LAST_MODIFIED),
            date: text(header::DATE),
            encoding: text(header::CONTENT_ENCODING),
        }
    }

    /// Whether the body is the range it says, and not that range packed by
    /// itself ([`Packing`]). A length that agrees shows it, and one that
    /// doesn't is wrong with or without a packing. Without one, it takes a
    /// `probed` server: one that named the same packing when it was asked for
    /// a single byte, and sent that.
    fn check_length(&self, probed: Option<&Encoding>) -> Result<(), EngineError> {
        let encoding = self.encoding.and_then(Encoding::named_by);
        let range = self.content_range.and_then(content_range_len);
        let agrees = match (self.content_length, range) {
            (Some(length), Some(range)) => length == range,
            (Some(_), None) => encoding.is_none(),
            (None, _) => encoding.is_none() || encoding.as_ref() == probed,
        };
        if agrees {
            return Ok(());
        }
        Err(EngineError::protocol(if encoding.is_some() {
            "it packs each part of the file by itself, so they can't be put together"
        } else {
            "it sent a part of the file that isn't as long as it says"
        }))
    }

    /// The validators of this answer; `total` is the size of the whole file
    /// as this answer states it.
    fn seen(&self, total: Option<u64>) -> Seen<'a> {
        Seen {
            total,
            etag: self.etag,
            last_modified: self.last_modified,
            date: self.date,
        }
    }
}

/// A range response must be `206`, come from the file the download started
/// with, start exactly where we asked and bring the bytes of that range.
pub(super) fn check_partial(
    answer: &Answer<'_>,
    expected_start: u64,
    meta: &mut FileMeta,
    sent_if_range: bool,
) -> Result<(), FetchError> {
    let mut same_file = |total| match meta.compare(answer.seen(total)) {
        Compared::Same => Ok(()),
        Compared::Changed(what) => Err(EngineError::file_changed(what).into()),
        Compared::Unsure(what) => Err(FetchError::AnotherEtag(what)),
    };
    if answer.status != StatusCode::PARTIAL_CONTENT {
        if sent_if_range && answer.status == StatusCode::OK {
            // A 200 to a request with `If-Range` should be the server saying
            // "I have another version, here it is". The whole file is in the
            // body, so its length is the file's size.
            same_file(answer.content_length)?;
            // Nothing it sent differs from our file, so the header is of no
            // use here. With no ETag in the answer the server has none for
            // this file, and could not have matched ours. With our own ETag
            // in it, the server doesn't compare: some caches answer every
            // `If-Range` with what they hold.
            return Err(FetchError::Unconfirmed);
        }
        EngineError::no_content(answer.status)?;
        return Err(EngineError::protocol(format!(
            "expected 206 Partial Content for a range request, got {}",
            answer.status
        ))
        .into());
    }
    let total = answer.content_range.and_then(content_range_total);
    same_file(total)?;
    let start = answer.content_range.and_then(content_range_start);
    if start != Some(expected_start) {
        return Err(EngineError::protocol(match start {
            Some(start) => format!(
                "it sent the file from byte {start} on, but was asked for byte {expected_start}"
            ),
            None => format!(
                "it didn't say which part of the file it sent when asked for byte {expected_start}"
            ),
        })
        .into());
    }
    answer.check_length(meta.encoding.as_ref())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use allmedia_net::{HopCookies, Url};

    use super::*;

    /// A file whose ETag has been seen twice.
    fn meta(etag: Option<&str>, last_modified: Option<&str>) -> FileMeta {
        FileMeta {
            total: 1000,
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
            trust: EtagTrust::Proven,
            encoding: None,
            partial: None,
        }
    }

    /// The same, as it is right after the probe.
    fn probed(etag: Option<&str>, last_modified: Option<&str>) -> FileMeta {
        FileMeta {
            trust: EtagTrust::New { other: None },
            ..meta(etag, last_modified)
        }
    }

    /// What condemns the file in this answer.
    fn difference(m: &FileMeta, seen: Seen<'_>) -> Option<String> {
        match m.clone().compare(seen) {
            Compared::Same => None,
            Compared::Changed(what) => Some(what),
            Compared::Unsure(what) => panic!("undecided: {what}"),
        }
    }

    const OLD: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
    const NEW: &str = "Thu, 22 Oct 2015 09:00:00 GMT";

    #[test]
    fn same_file_when_everything_sent_agrees() {
        let m = meta(Some("\"a\""), Some(OLD));
        let seen = Seen {
            total: Some(1000),
            etag: Some("\"a\""),
            last_modified: Some(OLD),
            date: Some(NEW),
        };
        assert_eq!(difference(&m, seen), None);
        // A server that sends nothing to compare can't contradict us.
        assert_eq!(difference(&m, Seen::default()), None);
        assert_eq!(difference(&meta(None, None), seen), None);
    }

    #[test]
    fn another_size_is_another_file() {
        let seen = Seen {
            total: Some(1001),
            etag: Some("\"a\""),
            ..Seen::default()
        };
        let what = difference(&meta(Some("\"a\""), None), seen).unwrap();
        assert!(what.contains("1000") && what.contains("1001"), "{what}");
    }

    #[test]
    fn another_etag_is_another_file() {
        let m = meta(Some("\"a\""), Some(OLD));
        let seen = |etag| Seen {
            total: Some(1000),
            etag: Some(etag),
            last_modified: Some(OLD),
            date: None,
        };
        assert!(difference(&m, seen("\"b\"")).is_some());
        // Weak and strong forms of one tag name the same bytes.
        assert_eq!(difference(&m, seen("W/\"a\"")), None);
        assert_eq!(
            difference(&meta(Some("W/\"a\""), None), seen("\"a\"")),
            None
        );
    }

    #[test]
    fn matching_etag_outranks_the_date() {
        let seen = Seen {
            etag: Some("\"a\""),
            last_modified: Some(NEW),
            ..Seen::default()
        };
        assert_eq!(difference(&meta(Some("\"a\""), Some(OLD)), seen), None);
    }

    #[test]
    fn another_date_is_another_file_when_there_is_no_etag() {
        let m = meta(None, Some(OLD));
        let seen = Seen {
            last_modified: Some(NEW),
            date: Some("Fri, 23 Oct 2015 10:00:00 GMT"),
            ..Seen::default()
        };
        assert!(difference(&m, seen).is_some());
        // Only one side has an ETag: the dates still decide.
        let with_etag = Seen {
            etag: Some("\"a\""),
            ..seen
        };
        assert!(difference(&m, with_etag).is_some());
    }

    #[test]
    fn a_date_that_is_just_the_time_of_the_answer_is_ignored() {
        let seen = Seen {
            last_modified: Some(NEW),
            date: Some(NEW),
            ..Seen::default()
        };
        assert_eq!(difference(&meta(None, Some(OLD)), seen), None);
    }

    /// An answer with this ETag, at some later time.
    fn named<'a>(etag: &'a str, last_modified: Option<&'a str>) -> Seen<'a> {
        Seen {
            total: Some(1000),
            etag: Some(etag),
            last_modified,
            date: Some("Fri, 23 Oct 2015 10:00:00 GMT"),
        }
    }

    #[test]
    fn three_etags_in_three_answers_mean_nothing() {
        let mut m = probed(Some("\"a\""), None);
        assert!(matches!(
            m.compare(named("\"b\"", None)),
            Compared::Unsure(_)
        ));
        assert_eq!(m.compare(named("\"c\"", None)), Compared::Same);
        assert_eq!(
            (m.trust.clone(), m.etag.clone()),
            (EtagTrust::Useless, None)
        );
        // From now on the size and the date decide.
        assert_eq!(m.compare(named("\"d\"", None)), Compared::Same);
        let longer = Seen {
            total: Some(1001),
            ..named("\"e\"", None)
        };
        assert!(matches!(m.compare(longer), Compared::Changed(_)));
    }

    #[test]
    fn the_same_other_etag_twice_stays_undecided_until_it_is_asked_again() {
        // Two connections that start together both meet the new file. What
        // makes it a changed one is the second answer to one of them.
        let mut m = probed(Some("\"a\""), None);
        for _ in 0..2 {
            assert!(matches!(
                m.compare(named("\"b\"", None)),
                Compared::Unsure(_)
            ));
        }
        assert_eq!(m.etag.as_deref(), Some("\"a\""));
    }

    #[test]
    fn a_date_that_stays_the_same_outvotes_an_etag_seen_once() {
        let mut m = probed(Some("\"a\""), Some(OLD));
        assert_eq!(m.compare(named("\"b\"", Some(OLD))), Compared::Same);
        assert_eq!(m.trust, EtagTrust::Useless);
        // Another date is still another file.
        assert!(matches!(
            m.compare(named("\"c\"", Some(NEW))),
            Compared::Changed(_)
        ));
        // The time of the answer is no such date.
        let mut m = probed(Some("\"a\""), Some(OLD));
        let now = Seen {
            date: Some(OLD),
            ..named("\"b\"", Some(OLD))
        };
        assert!(matches!(m.compare(now), Compared::Unsure(_)));
    }

    #[test]
    fn an_etag_seen_twice_is_believed_for_good() {
        let mut m = probed(Some("\"a\""), Some(OLD));
        assert_eq!(m.compare(named("\"a\"", Some(OLD))), Compared::Same);
        assert!(matches!(
            m.compare(named("\"b\"", Some(OLD))),
            Compared::Changed(_)
        ));
    }

    #[test]
    fn a_resume_goes_by_the_date_where_the_etag_varies() {
        let state = |etag: Option<&str>, last_modified: Option<&str>, etag_varies| ResumeState {
            total: 1000,
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
            etag_varies,
            segments: Vec::new(),
            ..ResumeState::default()
        };
        let info = |last_modified: Option<&str>| ProbeInfo {
            url: Url::parse("http://site.example/f").unwrap(),
            left_origin: false,
            packed: None,
            encoding: None,
            cookies: HopCookies::default(),
            total: Some(1000),
            ranges: true,
            etag: Some("\"new\"".into()),
            last_modified: last_modified.map(str::to_owned),
            filename: "f".into(),
            content_type: None,
        };
        let varying = state(None, Some(OLD), true);
        assert!(varying.matches(&info(Some(OLD))));
        assert!(!varying.matches(&info(Some(NEW))));
        assert!(!varying.matches(&info(None)));
        assert!(!state(None, None, true).matches(&info(None)), "no evidence");
        // A server that never sent an ETag is trusted as before.
        assert!(state(None, None, false).matches(&info(None)));

        // The new ETag is not taken up again, and the note is kept.
        let meta = FileMeta::new(1000, &info(Some(OLD)), Some(&varying));
        assert_eq!((meta.etag, meta.trust), (None, EtagTrust::Useless));
        // Bytes from before a pause make the saved ETag binding.
        let saved = state(Some("\"new\""), None, false);
        let meta = FileMeta::new(1000, &info(None), Some(&saved));
        assert_eq!(meta.trust, EtagTrust::Proven);

        // Records from before there was a note can still be read.
        let old = r#"{"total":1,"etag":null,"last_modified":null,"segments":[]}"#;
        let old: ResumeState = serde_json::from_str(old).unwrap();
        assert!(!old.etag_varies);
        assert!(!serde_json::to_string(&old).unwrap().contains("varies"));
        assert!(serde_json::to_string(&varying).unwrap().contains("varies"));
    }

    /// A `200` with the whole 1000-byte file, as a server sends when it
    /// can't confirm the `If-Range` it was asked with.
    fn whole_file() -> Answer<'static> {
        Answer {
            status: StatusCode::OK,
            content_length: Some(1000),
            ..Answer::default()
        }
    }

    #[test]
    fn a_whole_file_that_does_not_differ_does_not_condemn_ours() {
        // The server has no ETag for the file, so it could not have matched
        // ours, or it doesn't compare. Asking again without If-Range is the
        // way on.
        let m = meta(Some("\"a\""), Some(OLD));
        let unconfirmed = |answer| {
            matches!(
                check_partial(&answer, 0, &mut m.clone(), true),
                Err(FetchError::Unconfirmed)
            )
        };
        assert!(unconfirmed(whole_file()));
        // Neither does it need to state the length, or repeat the date.
        assert!(unconfirmed(Answer {
            content_length: None,
            last_modified: Some(OLD),
            ..whole_file()
        }));
        // Our own ETag, also as a weak one.
        for etag in ["\"a\"", "W/\"a\""] {
            assert!(unconfirmed(Answer {
                etag: Some(etag),
                ..whole_file()
            }));
        }
    }

    #[test]
    fn a_whole_file_that_differs_is_a_changed_file() {
        let m = meta(Some("\"a\""), Some(OLD));
        let changed = |answer| {
            matches!(
                check_partial(&answer, 0, &mut m.clone(), true),
                Err(FetchError::Other {
                    error: EngineError::FileChanged(_),
                    ..
                })
            )
        };
        assert!(changed(Answer {
            etag: Some("\"b\""),
            ..whole_file()
        }));
        assert!(changed(Answer {
            content_length: Some(1001),
            ..whole_file()
        }));
        assert!(changed(Answer {
            last_modified: Some(NEW),
            ..whole_file()
        }));
    }

    #[test]
    fn a_whole_file_is_never_taken_for_a_range() {
        let m = meta(Some("\"a\""), None);
        let refused = |answer, sent_if_range| {
            matches!(
                check_partial(&answer, 0, &mut m.clone(), sent_if_range),
                Err(FetchError::Other {
                    error: EngineError::Protocol(_),
                    ..
                })
            )
        };
        // No If-Range was sent, so a 200 is no answer to it: the server just
        // doesn't do ranges here.
        let ours = Answer {
            etag: Some("\"a\""),
            ..whole_file()
        };
        assert!(refused(whole_file(), false));
        assert!(refused(ours, false));
    }

    #[test]
    fn a_range_of_our_file_is_accepted() {
        let m = meta(Some("\"a\""), None);
        let range = Answer {
            status: StatusCode::PARTIAL_CONTENT,
            content_range: Some("bytes 100-199/1000"),
            content_length: Some(100),
            etag: Some("\"a\""),
            ..Answer::default()
        };
        assert!(check_partial(&range, 100, &mut m.clone(), true).is_ok());
        // A server without an ETag can't contradict us.
        let bare = Answer {
            etag: None,
            ..range
        };
        assert!(check_partial(&bare, 100, &mut m.clone(), false).is_ok());
        assert!(matches!(
            check_partial(&range, 200, &mut m.clone(), true),
            Err(FetchError::Other {
                error: EngineError::Protocol(_),
                ..
            })
        ));
        // The words are read by users.
        let words = |answer: Answer<'_>| match check_partial(&answer, 200, &mut m.clone(), true) {
            Err(FetchError::Other { error, .. }) => error.to_string(),
            other => panic!("expected an error, got {other:?}"),
        };
        assert_eq!(
            words(range),
            "server error: it sent the file from byte 100 on, but was asked for byte 200"
        );
        let nowhere = Answer {
            content_range: None,
            ..range
        };
        assert_eq!(
            words(nowhere),
            "server error: it didn't say which part of the file it sent when asked for byte 200"
        );
        let other = Answer {
            etag: Some("\"b\""),
            ..range
        };
        assert!(matches!(
            check_partial(&other, 100, &mut m.clone(), true),
            Err(FetchError::Other {
                error: EngineError::FileChanged(_),
                ..
            })
        ));
    }

    #[test]
    fn a_range_that_was_packed_by_itself_is_refused() {
        let range = |encoding, content_length| Answer {
            status: StatusCode::PARTIAL_CONTENT,
            content_range: Some("bytes 100-199/1000"),
            content_length,
            encoding,
            ..Answer::default()
        };
        let (gzip, weird) = (Some("gzip"), Some("weird"));
        for (probed, answer, accepted) in [
            // As many bytes as the range has.
            (gzip, range(gzip, Some(100)), true),
            (None, range(gzip, Some(100)), true),
            (None, range(weird, Some(100)), true),
            (gzip, range(gzip, Some(61)), false),
            (None, range(gzip, Some(123)), false),
            // Also where nobody knows the packing, or none is named.
            (weird, range(weird, Some(61)), false),
            (None, range(None, Some(61)), false),
            // It doesn't say how many: then the probe has to have seen it.
            (gzip, range(gzip, None), true),
            (weird, range(weird, None), true),
            (None, range(gzip, None), false),
            (None, range(weird, None), false),
            (Some("br"), range(gzip, None), false),
            (weird, range(gzip, None), false),
            (weird, range(Some("binary"), None), false),
            (None, range(None, None), true),
            (None, range(Some("identity"), None), true),
        ] {
            let mut meta = FileMeta {
                encoding: probed.and_then(Encoding::named_by),
                ..meta(None, None)
            };
            let checked = check_partial(&answer, 100, &mut meta, false);
            assert_eq!(checked.is_ok(), accepted, "{probed:?} {answer:?}");
        }
    }

    #[test]
    fn only_a_strong_etag_goes_into_if_range() {
        assert_eq!(strong_etag("\"a\""), Some("\"a\""));
        assert_eq!(strong_etag("W/\"a\""), None);
        assert_eq!(strong_etag("a"), None, "not a valid tag");
        assert_eq!(strong_etag("\""), None, "one quote is not a tag");
    }
}
