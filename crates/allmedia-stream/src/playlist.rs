//! Fetching a playlist or a manifest: a bounded read, then the parser.

use allmedia_hls::{HlsError, Playlist};
use allmedia_net::{
    decode_text,
    header::{CONTENT_TYPE, HeaderValue},
    names_encoding,
};
use url::Url;

use crate::{
    Limits, StreamError,
    aside::{Wanted, aside},
    estimate,
    request::Sender,
};

/// A playlist and where it really came from.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub(crate) playlist: Playlist,
    /// The address after redirects. Every link in `playlist` is resolved
    /// against it.
    pub(crate) url: Url,
    /// How long its text is.
    pub(crate) bytes: u64,
}

/// The text of a playlist or a manifest, as it came.
#[derive(Debug)]
pub(crate) struct Answer {
    body: Vec<u8>,
    content_type: Option<HeaderValue>,
    /// The address after redirects.
    pub(crate) url: Url,
}

impl Answer {
    /// How many bytes came.
    pub(crate) fn bytes(&self) -> u64 {
        self.body.len() as u64
    }

    /// A playlist as text. Those are in UTF-8, whatever the server says. The
    /// bytes and a text made from them are never both kept.
    fn into_playlist(self) -> String {
        String::from_utf8(self.body)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }

    /// A DASH manifest as text. It is XML, and so in the encoding of its byte
    /// order mark, else the one in the `Content-Type`, else the one its own
    /// XML declaration names, else in UTF-8. A name that stands for no
    /// encoding counts as none, wherever it is.
    ///
    /// # Errors
    ///
    /// [`StreamError::PlaylistTooLarge`] when the text is longer than
    /// [`Limits::max_playlist_bytes`]. A sign of one byte can take three in
    /// it, so a body within the limit can bring a text far past it.
    pub(crate) fn into_manifest(self, limits: &Limits) -> Result<String, StreamError> {
        let content_type = self
            .content_type
            .filter(names_encoding)
            .unwrap_or_else(|| type_by_declaration(&self.body));
        let text = decode_text(self.body, Some(&content_type));
        let limit = limits.max_playlist_bytes;
        if text.len() as u64 > limit {
            return Err(StreamError::PlaylistTooLarge { limit });
        }
        Ok(text)
    }
}

/// How far into a manifest its XML declaration is looked for.
const DECLARED_WITHIN: usize = 1024;

/// The names of UTF-16 in the Encoding Standard. A declaration that can be
/// read byte by byte is not in it, so there they mean nothing.
const UTF_16_NAMES: [&str; 9] = [
    "utf-16",
    "utf-16le",
    "utf-16be",
    "ucs-2",
    "iso-10646-ucs-2",
    "csunicode",
    "unicode",
    "unicodefeff",
    "unicodefffe",
];

/// What the `Content-Type` of a manifest would be if the server had named the
/// encoding that the manifest names itself.
fn type_by_declaration(body: &[u8]) -> HeaderValue {
    let head = &body[..body.len().min(DECLARED_WITHIN)];
    // UTF-16 without a byte order mark shows in the first letters.
    let name = if head.starts_with(b"<\0?\0x\0") {
        Some("utf-16le")
    } else if head.starts_with(b"\0<\0?\0x") {
        Some("utf-16be")
    } else {
        declared_encoding(head)
    };
    name.and_then(|name| format!("application/dash+xml; charset={name}").parse().ok())
        .unwrap_or(HeaderValue::from_static("application/dash+xml"))
}

/// `windows-1251` of `<?xml version="1.0" encoding="windows-1251"?>`.
fn declared_encoding(head: &[u8]) -> Option<&str> {
    let declaration = head.trim_ascii_start().strip_prefix(b"<?xml")?;
    let end = declaration.iter().position(|byte| *byte == b'>')?;
    let declaration = std::str::from_utf8(&declaration[..end]).ok()?;
    let (_, value) = declaration.split_once("encoding")?;
    let value = value.trim_start().strip_prefix('=')?.trim_start();
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let name = value[1..].split_once(quote)?.0.trim();
    let is_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:".contains(&byte));
    let is_utf_16 = UTF_16_NAMES
        .iter()
        .any(|utf_16| name.eq_ignore_ascii_case(utf_16));
    (is_name && !is_utf_16).then_some(name)
}

/// Fetches the text at `url`.
///
/// No more than [`Limits::max_playlist_bytes`] are read, also when the
/// server declares less or nothing, and the bound counts the text after any
/// compression is undone. An address longer than
/// [`Limits::max_link_bytes`] is refused: the one asked for before it is
/// asked for, and the one a redirect led to before its answer is read.
pub(crate) async fn read(
    sender: &Sender,
    url: &Url,
    limits: &Limits,
) -> Result<Answer, StreamError> {
    let too_long = || StreamError::LinkTooLong {
        piece: None,
        limit: limits.max_link_bytes,
    };
    if url.as_str().len() > limits.max_link_bytes {
        return Err(too_long());
    }
    let request = sender.playlist(url);
    let mut response = match sender.send(request).await {
        Ok(response) => response,
        Err(error) if error.is_link_expired() => {
            return Err(StreamError::Expired {
                piece: None,
                status: error.status().map_or(0, |status| status.as_u16()),
            });
        }
        Err(error) => return Err(StreamError::Net(error)),
    };

    // Every relative link in the playlist becomes as long as this address,
    // so its length is settled before a byte of the playlist is read.
    if response.url().as_str().len() > limits.max_link_bytes {
        return Err(too_long());
    }

    let limit = limits.max_playlist_bytes;
    let too_large = || StreamError::PlaylistTooLarge { limit };
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(StreamError::Net)? {
        if body.len() as u64 + chunk.len() as u64 > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    // The host slot is given back here, before anybody parses.
    Ok(Answer {
        body,
        content_type: response.headers().get(CONTENT_TYPE).cloned(),
        url: response.url().clone(),
    })
}

/// Fetches and parses the playlist at `url`, as [`read`] does.
///
/// A playlist with a link longer than [`Limits::max_link_bytes`] in its
/// text, or whose links come to more than [`Limits::max_resolved_bytes`], is
/// refused before it is parsed.
pub(crate) async fn load(
    sender: &Sender,
    url: &Url,
    limits: &Limits,
) -> Result<Loaded, StreamError> {
    let answer = read(sender, url, limits).await?;
    let limits = limits.clone();
    aside(move |wanted| parse(answer, &limits, wanted)).await
}

fn parse(answer: Answer, limits: &Limits, wanted: &Wanted) -> Result<Loaded, StreamError> {
    let (url, bytes) = (answer.url.clone(), answer.bytes());
    let text = answer.into_playlist();
    estimate::resolved_bytes(&text, &url, limits, wanted)?;
    let parser_limits = allmedia_hls::Limits {
        max_segments: limits.max_segments,
        ..allmedia_hls::Limits::default()
    };
    let playlist =
        allmedia_hls::parse_with(&text, &url, &parser_limits).map_err(|error| match error {
            HlsError::TooManySegments { limit } => StreamError::TooManySegments { limit },
            other => StreamError::Playlist(other),
        })?;
    Ok(Loaded {
        playlist,
        url,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of a manifest that came with this `Content-Type`.
    fn text(body: &[u8], content_type: &str) -> String {
        let answer = Answer {
            body: body.to_vec(),
            content_type: (!content_type.is_empty()).then(|| content_type.parse().unwrap()),
            url: Url::parse("https://media.example/m.mpd").unwrap(),
        };
        answer.into_manifest(&Limits::default()).unwrap()
    }

    /// A manifest with one letter outside ASCII, written as `letter`.
    fn manifest(declaration: &str, letter: &[u8]) -> Vec<u8> {
        [declaration.as_bytes(), b"<MPD id='", letter, b"'/>"].concat()
    }

    #[test]
    fn a_manifest_is_read_in_the_encoding_it_declares() {
        for (declaration, letter, expected) in [
            (
                "<?xml version='1.0' encoding='ISO-8859-1'?>",
                &b"\xe9"[..],
                "\u{e9}",
            ),
            (
                "<?xml version=\"1.0\" encoding = \"windows-1251\" ?>",
                b"\xe9",
                "\u{439}",
            ),
            (
                "\n <?xml version='1.0' encoding='Shift_JIS'?>\n",
                b"\x83\x65",
                "\u{30c6}",
            ),
            (
                "<?xml version='1.0' encoding='utf-8'?>",
                b"\xc3\xa9",
                "\u{e9}",
            ),
            // Without a word on it, or one that means nothing, it is UTF-8.
            ("", b"\xc3\xa9", "\u{e9}"),
            ("", b"\xe9", "\u{fffd}"),
            ("<?xml version='1.0'?>", b"\xc3\xa9", "\u{e9}"),
            (
                "<?xml version='1.0' encoding='klingon'?>",
                b"\xc3\xa9",
                "\u{e9}",
            ),
            (
                "<?xml version='1.0' encoding='a; b=\u{e9}'?>",
                b"\xc3\xa9",
                "\u{e9}",
            ),
            (
                "<?xml version='1.0' encoding='latin1",
                b"\xc3\xa9",
                "\u{e9}",
            ),
            ("<?xml version='1.0' encoding=''?>", b"\xc3\xa9", "\u{e9}"),
        ] {
            let body = manifest(declaration, letter);
            let expected = format!("{declaration}<MPD id='{expected}'/>");
            for content_type in [
                "",
                "application/dash+xml",
                "text/xml",
                "text/html",
                "video/mp4",
                // Names that stand for no encoding say nothing either.
                "application/dash+xml; charset=binary",
                "application/dash+xml; charset=",
                "application/dash+xml; charset",
                "text/xml; charset=\"\"",
            ] {
                assert_eq!(text(&body, content_type), expected, "{content_type}");
            }
        }
    }

    #[test]
    fn the_server_and_a_byte_order_mark_come_before_the_declaration() {
        let latin = "<?xml version='1.0' encoding='ISO-8859-1'?>";
        let body = manifest(latin, b"\xe9");
        let cyrillic = text(&body, "application/dash+xml; Charset=windows-1251");
        assert!(cyrillic.ends_with("<MPD id='\u{439}'/>"), "{cyrillic}");

        let mut body = b"\xef\xbb\xbf".to_vec();
        body.extend(manifest(latin, b"\xc3\xa9"));
        for content_type in ["", "text/xml; charset=windows-1251"] {
            let marked = text(&body, content_type);
            assert_eq!(marked, format!("{latin}<MPD id='\u{e9}'/>"));
        }
    }

    /// The size limit is for what was sent and for the text it makes.
    #[test]
    fn a_manifest_that_is_too_long_once_it_is_read_is_refused() {
        let windows = "<?xml version='1.0' encoding='windows-1252'?>";
        for (declaration, letter) in [(windows, 0x80), ("", 0xff)] {
            // Three bytes in the text for each of these.
            let body = manifest(declaration, &[letter; 100]);
            let read = |max_playlist_bytes: usize| {
                let answer = Answer {
                    body: body.clone(),
                    content_type: None,
                    url: Url::parse("https://media.example/m.mpd").unwrap(),
                };
                answer.into_manifest(&Limits {
                    max_playlist_bytes: max_playlist_bytes as u64,
                    ..Limits::default()
                })
            };
            let length = body.len() + 200;
            assert_eq!(read(length).unwrap().len(), length);
            let refused = read(length - 1).unwrap_err();
            assert!(
                matches!(refused, StreamError::PlaylistTooLarge { limit } if limit == length as u64 - 1),
                "{refused}"
            );
        }
    }

    #[test]
    fn utf_16_is_told_by_its_bytes_and_not_by_its_name() {
        let written = "<?xml version='1.0' encoding='UTF-16'?><MPD id='\u{e9}'/>";
        let little: Vec<u8> = written.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = written.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let marked = [&b"\xff\xfe"[..], &little].concat();
        for body in [little, big, marked] {
            assert_eq!(text(&body, "application/dash+xml"), written);
        }
        for name in UTF_16_NAMES {
            let name = name.to_ascii_uppercase();
            let written = format!("<?xml version='1.0' encoding='{name}'?><MPD id='\u{e9}'/>");
            assert_eq!(text(written.as_bytes(), ""), written);
        }
    }
}
