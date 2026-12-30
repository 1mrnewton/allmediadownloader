//! Not a site: what a file itself tells, where its site doesn't. The size of
//! the picture in an MP4 file is in its index, and a small part of the file is
//! enough to read it. What kind of sound it is, its server states or its first
//! bytes show.

use std::time::Duration;

use allmedia_extract::{
    ExtractCx, Url,
    types::FormatKind,
    util::{ext_from_mime, kind_from_mime},
};
use allmedia_net::SendOptions;
use tokio::time::Instant;
use tracing::debug;

/// How much of a file is asked for. The index says how big the picture is
/// before it lists where everything is, which is the long part of it.
const PART: u64 = 64 * 1024;

/// How much of a file shows what kind of sound it is.
const START: u64 = 16;

/// How long the looks at the files of one post may take together, waits for a
/// free connection included. What they tell is a detail of a post that is
/// known by then: it is not worth the waits and repeats of a request for the post
/// itself, which a server that is busy or silent can draw out to two minutes.
const LIMIT: Duration = Duration::from_secs(5);

/// Looks at the files of one post, for as long as there is time.
pub(crate) struct Looks {
    left: Duration,
}

impl Default for Looks {
    fn default() -> Self {
        Self { left: LIMIT }
    }
}

impl Looks {
    /// The size of the picture in the file at `url`, as it is shown. `None` if
    /// the file can't be had, is no MP4, or takes longer than there is time.
    ///
    /// Takes one request for a file made for the web, which starts with its
    /// index. One as a camera writes it has the index at its end and takes
    /// two. Neither is repeated, and once the time is up none is made.
    pub(crate) async fn size_of(
        &mut self,
        cx: &ExtractCx,
        url: &Url,
        headers: &[(String, String)],
    ) -> Option<(u32, u32)> {
        self.within(look(cx, url, headers)).await
    }

    /// The extension for the kind of sound that the file at `url` is. `None` if
    /// it can't be had, or is no sound that is known here.
    ///
    /// What the server states counts if it is a sound. Many servers call any
    /// file a video, or say nothing of it: then its first bytes tell. Takes one
    /// request, for these.
    pub(crate) async fn sound_of(
        &mut self,
        cx: &ExtractCx,
        url: &Url,
        headers: &[(String, String)],
    ) -> Option<&'static str> {
        let start = self.within(part(cx, url, headers, 0, START)).await?;
        let stated = start.content_type.as_deref().and_then(sound_called);
        stated.or_else(|| sound_starting(&start.bytes))
    }

    async fn within<T>(&mut self, look: impl Future<Output = Option<T>>) -> Option<T> {
        if self.left.is_zero() {
            return None;
        }
        let start = Instant::now();
        let found = tokio::time::timeout(self.left, look).await;
        self.left = self.left.saturating_sub(start.elapsed());
        found.unwrap_or_else(|_| {
            debug!("no time left to look at the files of this post");
            None
        })
    }
}

/// The extension for a type of media that is a sound. A list of streams has
/// an `audio/` type as well and is none.
pub(crate) fn sound_called(mime: &str) -> Option<&'static str> {
    let is_sound = kind_from_mime(mime, "") == FormatKind::AudioOnly;
    ext_from_mime(mime).filter(|_| is_sound)
}

/// The extension for a sound whose file starts with these bytes.
fn sound_starting(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"ID3") {
        return Some("mp3");
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        return Some("m4a");
    }
    // Both kinds of frame start with a row of ones, and then say which layer
    // of MPEG audio they are. It is the third for MP3. AAC has none, and one
    // more bit in its row.
    let &[0xff, second, third, ..] = bytes else {
        return None;
    };
    let (version, layer) = (second >> 3 & 0b11, second >> 1 & 0b11);
    match layer {
        0b00 if second & 0xf0 == 0xf0 => Some("aac"),
        // The rest are values that no frame has.
        0b01 if second & 0xe0 == 0xe0 && version != 0b01 => {
            let (bitrate, rate) = (third >> 4, third >> 2 & 0b11);
            (bitrate != 0b1111 && rate != 0b11).then_some("mp3")
        }
        _ => None,
    }
}

async fn look(cx: &ExtractCx, url: &Url, headers: &[(String, String)]) -> Option<(u32, u32)> {
    let start = part(cx, url, headers, 0, PART).await?.bytes;
    if start.get(4..8) != Some(b"ftyp") {
        return None;
    }
    match index(&start)? {
        Index::Here(index) => in_index(index),
        Index::At(at) => match index(&part(cx, url, headers, at, PART).await?.bytes)? {
            Index::Here(index) => in_index(index),
            Index::At(_) => None,
        },
    }
}

/// The start of an answer.
struct Part {
    /// The type of the file, as the server states it.
    content_type: Option<String>,
    bytes: Vec<u8>,
}

/// `len` bytes of the file, or what there is.
///
/// [`ExtractCx`] repeats a request that failed, after as long a wait as the
/// server asks for. So this one goes to the client below it.
///
/// It may come packed and is unpacked here, as a page is. [`allmedia_net::Net`]
/// does not offer that for a part, so the request says it.
async fn part(
    cx: &ExtractCx,
    url: &Url,
    headers: &[(String, String)],
    from: u64,
    len: u64,
) -> Option<Part> {
    let range = format!("bytes={from}-{}", from.checked_add(len - 1)?);
    let net = cx.net();
    let mut request = net
        .get(url.clone())
        .header("Range", range)
        .header("Accept-Encoding", "gzip");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let options = SendOptions::new().once().each_hop(cx.hop_headers());
    let response = net.send_with(request.build().ok()?, &options).await;
    let mut response = match response {
        Ok(response) => response,
        Err(error) => {
            debug!(%error, "a file of the post can't be looked at");
            return None;
        }
    };
    // A server without ranges sends the file from its start.
    if from > 0 && response.status().as_u16() != 206 {
        return None;
    }
    let content_type = response.headers().get("content-type");
    let content_type = content_type.and_then(|value| Some(value.to_str().ok()?.to_owned()));
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        // Of a file that breaks off, the start may do.
        let Ok(Some(chunk)) = response.chunk().await else {
            break;
        };
        bytes.extend_from_slice(&chunk);
    }
    Some(Part {
        content_type,
        bytes,
    })
}

/// One of the boxes that an MP4 file is made of.
struct Boxed<'a> {
    kind: &'a [u8],
    /// What there is of its content.
    body: &'a [u8],
    /// Where the next one starts, perhaps behind the bytes at hand.
    end: u64,
}

fn boxes(bytes: &[u8]) -> impl Iterator<Item = Boxed<'_>> {
    let mut at = 0_u64;
    std::iter::from_fn(move || {
        let rest = bytes.get(usize::try_from(at).ok()?..)?;
        let (header, size) = match u32::from_be_bytes(field(rest, 0)?) {
            // It goes on to the end of the file.
            0 => (8, u64::MAX - at),
            1 => (16, u64::from_be_bytes(field(rest, 8)?)),
            size => (8, size.into()),
        };
        at = at.checked_add(size)?;
        let there = usize::try_from(size).map_or(rest.len(), |size| size.min(rest.len()));
        Some(Boxed {
            kind: rest.get(4..8)?,
            body: rest.get(header..there)?,
            end: at,
        })
    })
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at + N)?.try_into().ok()
}

enum Index<'a> {
    /// The index, or its start.
    Here(&'a [u8]),
    /// It can only be behind the bytes at hand, from here on.
    At(u64),
}

/// Looks for the index among the outermost boxes.
fn index(bytes: &[u8]) -> Option<Index<'_>> {
    let mut end = 0;
    for found in boxes(bytes) {
        if found.kind == b"moov" {
            return Some(Index::Here(found.body));
        }
        end = found.end;
    }
    (end >= bytes.len() as u64).then_some(Index::At(end))
}

/// The size of the first track that has a picture.
fn in_index(index: &[u8]) -> Option<(u32, u32)> {
    boxes(index)
        .filter(|found| found.kind == b"trak")
        .find_map(|track| {
            let header = boxes(track.body).find(|found| found.kind == b"tkhd")?;
            in_track_header(header.body)
        })
}

/// A track of sound is 0 by 0.
fn in_track_header(header: &[u8]) -> Option<(u32, u32)> {
    // Version 1 has 64 bits for each of three times, not 32.
    let turn = if *header.first()? == 1 { 52 } else { 40 };
    let number = |at: usize| Some(u32::from_be_bytes(field(header, turn + at)?));
    // With 16 bits after the point.
    let (width, height) = (number(36)? >> 16, number(40)? >> 16);
    if width == 0 || height == 0 {
        return None;
    }
    // A phone held upright records a picture that lies on its side and says
    // by how much to turn it.
    let is_on_its_side = number(0)? == 0 && number(16)? == 0;
    Some(if is_on_its_side {
        (height, width)
    } else {
        (width, height)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_net::{Net, NetConfig};
    use allmedia_testkit::{Page, ServerConfig, serve, serve_pages_logged};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let size = u32::try_from(body.len() + 8).expect("size");
        [&size.to_be_bytes(), &kind[..], body].concat()
    }

    /// A track as wide and high as this, turned by a quarter or not.
    fn track(version: u8, (width, height): (u32, u32), is_turned: bool) -> Vec<u8> {
        let one = 1_u32 << 16;
        let turn = if is_turned {
            [0, one, 0, one.wrapping_neg(), 0, 0, 0, 0, 1 << 30]
        } else {
            [one, 0, 0, 0, one, 0, 0, 0, 1 << 30]
        };
        let mut header = vec![0; if version == 1 { 52 } else { 40 }];
        header[0] = version;
        for number in turn.into_iter().chain([width << 16, height << 16]) {
            header.extend(number.to_be_bytes());
        }
        boxed(
            b"trak",
            &[boxed(b"edts", &[0; 9]), boxed(b"tkhd", &header)].concat(),
        )
    }

    fn moov(tracks: &[Vec<u8>]) -> Vec<u8> {
        boxed(
            b"moov",
            &[boxed(b"mvhd", &[0; 100]), tracks.concat()].concat(),
        )
    }

    fn head() -> Vec<u8> {
        boxed(b"ftyp", b"isom\0\0\x02\0isommp41")
    }

    /// The size, where the index is in the bytes at hand.
    fn size(bytes: &[u8]) -> Option<(u32, u32)> {
        match index(bytes)? {
            Index::Here(index) => in_index(index),
            Index::At(_) => None,
        }
    }

    #[test]
    fn the_first_track_with_a_picture_counts() {
        let sound = || track(0, (0, 0), false);
        for (tracks, want) in [
            (vec![track(0, (720, 1280), false)], Some((720, 1280))),
            (vec![sound(), track(1, (736, 414), false)], Some((736, 414))),
            (vec![track(0, (1920, 1080), true)], Some((1080, 1920))),
            (vec![sound()], None),
            (Vec::new(), None),
        ] {
            assert_eq!(size(&[head(), moov(&tracks)].concat()), want);
        }
    }

    #[test]
    fn what_the_first_bytes_of_a_sound_say() {
        for (bytes, want) in [
            (&b"ID3\x03\0\0"[..], Some("mp3")),
            // MPEG 1, 2 and 2.5, each with a checksum and without.
            (b"\xff\xfb\x90\x64", Some("mp3")),
            (b"\xff\xfa\x90\x64", Some("mp3")),
            (b"\xff\xf3\x40\xc0", Some("mp3")),
            (b"\xff\xe2\x40\xc0", Some("mp3")),
            (b"\xff\xf1\x50\x80", Some("aac")),
            (b"\xff\xf8\x50\x80", Some("aac")),
            (b"\0\0\0\x1cftypmp42", Some("m4a")),
            // Frames that can't be, and other layers.
            (b"\xff\xfb\xf0\x64", None),
            (b"\xff\xfb\x9c\x64", None),
            (b"\xff\xeb\x90\x64", None),
            (b"\xff\xe1\x50\x80", None),
            (b"\xff\xfd\x90\x64", None),
            // Text in UTF-16, and a picture.
            (b"\xff\xfe<\0h\0", None),
            (b"\xff\xd8\xff\xe0", None),
            (b"<html>", None),
            (b"\xff\xfb", None),
            (b"", None),
        ] {
            assert_eq!(sound_starting(bytes), want, "{bytes:x?}");
        }
    }

    #[test]
    fn types_that_are_sounds() {
        for (mime, want) in [
            ("audio/mpeg", Some("mp3")),
            (" Audio/MP4; codecs=\"mp4a.40.2\"", Some("m4a")),
            ("audio/aac", Some("aac")),
            ("audio/x-unheard-of", None),
            ("audio/mpegurl", None),
            ("video/mp4", None),
            ("application/octet-stream", None),
            ("", None),
        ] {
            assert_eq!(sound_called(mime), want, "{mime}");
        }
    }

    #[test]
    fn an_index_that_is_cut_short() {
        let picture = moov(&[track(0, (720, 1280), false), boxed(b"trak", &[0; 500])]);
        let whole = [head(), picture].concat();
        assert_eq!(size(&whole[..whole.len() - 400]), Some((720, 1280)));
        // However it is cut, or whatever stands in a place, there is an end.
        for end in 0..whole.len() {
            size(&whole[..end]);
            for byte in [0, 1, 0xff] {
                let mut broken = whole.clone();
                broken[end] = byte;
                size(&broken);
            }
        }
    }

    #[test]
    fn where_the_index_can_only_be_behind() {
        let at = |bytes: &[u8]| match index(bytes) {
            Some(Index::At(at)) => Some(at),
            _ => None,
        };
        let start = head();
        let pictures = |size: &[u8]| [&start, size].concat();
        let after = start.len() as u64;
        assert_eq!(at(&pictures(b"\0\x10\0\0mdat")), Some(after + (1 << 20)));
        assert_eq!(
            at(&pictures(b"\0\0\0\x01mdat\0\0\0\x02\0\0\0\0")),
            Some(after + (2 << 32))
        );
        // Nothing comes after one without an end.
        assert_eq!(at(&pictures(b"\0\0\0\0mdat")), Some(u64::MAX));
        assert_eq!(
            at(&pictures(b"\0\0\0\x01mdat\xff\xff\xff\xff\xff\xff\xff\xff")),
            None
        );
        // No box is smaller than its own header.
        assert_eq!(at(&pictures(b"\0\0\0\x07mdat")), None);
    }

    /// As the app has it: other requests are repeated.
    fn cx() -> ExtractCx {
        ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
    }

    #[tokio::test]
    async fn an_index_at_the_end_takes_a_second_request() {
        let server = serve(ServerConfig::new(0)).await;
        let picture = moov(&[track(0, (1080, 1620), false)]);
        let pictures = boxed(b"mdat", &vec![7; 1 << 20]);
        let front = [head(), picture.clone(), pictures.clone()].concat();
        let back = [head(), pictures, picture].concat();
        server.add_body("/front.mp4", front, "a");
        server.add_body("/back.mp4", back, "b");
        for (path, requests) in [("/front.mp4", 1), ("/back.mp4", 2)] {
            let looks = &mut Looks::default();
            let size = looks.size_of(&cx(), &server.url_for(path), &[]).await;
            assert_eq!(size, Some((1080, 1620)), "{path}");
            assert_eq!(server.state.requests_to(path).len(), requests, "{path}");
        }
    }

    #[tokio::test]
    async fn files_that_do_not_tell() {
        let pictures = [head(), boxed(b"mdat", &vec![7; 1 << 20])].concat();
        let front = [head(), moov(&[track(0, (720, 1280), false)])].concat();
        let server = serve_pages_logged(vec![
            // This server knows no ranges, so the end can't be asked for.
            Page::new("/back", "video/mp4", pictures),
            Page::new("/page", "text/html", "<html><body>Sorry</body></html>"),
            Page::new("/empty", "video/mp4", ""),
            Page::new("/refused", "video/mp4", "").with_status(403),
            Page::new("/broken", "video/mp4", "").with_status(503),
            Page::new("/busy", "video/mp4", "")
                .with_status(429)
                .with_header("Retry-After", "3600"),
            // But the start comes first anyway.
            Page::new("/front", "video/mp4", front),
        ])
        .await;
        for (path, want, requests) in [
            ("/back", None, 2),
            ("/page", None, 1),
            ("/empty", None, 1),
            ("/refused", None, 1),
            // Not asked again, now or later.
            ("/broken", None, 1),
            ("/busy", None, 1),
            ("/front", Some((720, 1280)), 1),
        ] {
            let url = Url::parse(&format!("{}{path}", server.base)).expect("url");
            let agent = [("User-Agent".to_owned(), "patched/1".to_owned())];
            let looks = &mut Looks::default();
            assert_eq!(looks.size_of(&cx(), &url, &agent).await, want, "{path}");
            let asked = server.requests_to(path);
            assert_eq!(asked.len(), requests, "{path}");
            assert_eq!(asked[0].header("range"), Some("bytes=0-65535"));
            assert_eq!(asked[0].header("user-agent"), Some("patched/1"));
        }
    }

    /// Every line of the request, so that a change to it is made on purpose.
    #[tokio::test]
    async fn the_request_and_an_answer_that_is_packed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let host = listener.local_addr().expect("address").to_string();
        // `gzip` of the bytes "ftyp", stored and not made smaller.
        let packed = b"\x1f\x8b\x08\0\0\0\0\0\0\xff\x01\x04\0\xfb\xffftyp";
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.expect("read"));
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nConnection: close\r\n\r\n";
            let answer = [head.as_bytes(), packed].concat();
            socket.write_all(&answer).await.expect("write");
            String::from_utf8(request).expect("text")
        });
        let url = Url::parse(&format!("http://{host}/a.mp4")).expect("url");
        let found = part(&cx(), &url, &[], 0, 4).await.expect("a part");
        assert_eq!(found.bytes, b"ftyp");
        let agent = allmedia_net::DEFAULT_USER_AGENT;
        assert_eq!(
            server.await.expect("server"),
            format!(
                "GET /a.mp4 HTTP/1.1\r\nrange: bytes=0-3\r\naccept-encoding: gzip\r\n\
                 accept: */*\r\nuser-agent: {agent}\r\nhost: {host}\r\n\r\n"
            )
        );
    }

    #[tokio::test]
    async fn a_server_that_never_answers() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = silent.local_addr().expect("address");
        let url = Url::parse(&format!("http://{address}/a.mp4")).expect("url");
        let cx = cx();
        let mut looks = Looks {
            left: Duration::from_millis(100),
        };
        assert_eq!(looks.size_of(&cx, &url, &[]).await, None);
        assert_eq!(looks.left, Duration::ZERO);
        // The next file of the post is not waited for as well: it is not even
        // asked for. A look with time would find this one.
        let server = serve(ServerConfig::new(0)).await;
        let file = [head(), moov(&[track(0, (720, 1280), false)])].concat();
        server.add_body("/next.mp4", file, "a");
        let next = server.url_for("/next.mp4");
        assert_eq!(looks.size_of(&cx, &next, &[]).await, None);
        assert_eq!(server.state.requests_to("/next.mp4").len(), 0);
        let size = Looks::default().size_of(&cx, &next, &[]).await;
        assert_eq!(size, Some((720, 1280)));
        // Nothing of it is left: the connection is free for others.
        let limiter = cx.net().limiter();
        assert_eq!(limiter.available(&url).ok(), Some(limiter.max_per_host()));
    }
}
