# allmedia-stream

Brings the pieces of an HLS or DASH stream to disk: it reads the playlist or
manifest, downloads the initialization section and every segment into a
folder, and hands back the files in playback order. It does not join them. A
muxer takes it from there.

- **In parallel**: six pieces at a time unless you say otherwise, through
  one shared [`allmedia-net`](../allmedia-net) client, so its per-host
  limits and retries apply.
- **Resumable**: a small state file in the folder records the complete
  pieces. A second fetch into the same folder asks only for what is missing,
  also after the links were signed anew, if the caller says what the stream
  is.
- **All or an error**: a piece is written under a temporary name and renamed
  when it is complete and checked. A fetch returns every piece or an error
  that names what failed; nothing partial is reported as success.
- **Byte ranges** (`EXT-X-BYTERANGE`) are asked for with `Range` and must
  come back as exactly those bytes.
- **Bounded**: a playlist is text from a server nobody vouches for. Its
  size, its segment count and the size of every piece have limits, stated
  below.
- **Honest about what it does not do**: a live stream, an encrypted stream
  and a stream under DRM each end in their own error before a single piece
  is asked for.

Playlists are parsed by [`allmedia-hls`](../allmedia-hls) and manifests by
[`allmedia-dash`](../allmedia-dash), both off the task that waits, so a cancel
is heard at once. Needs a tokio runtime. No global state, no logger.

What follows is about HLS and holds for DASH as well, unless [DASH](#dash)
says otherwise.

## Example

```rust,no_run
use std::path::Path;

use allmedia_net::{Net, NetConfig};
use allmedia_stream::{FetchOptions, Limits, Plan, StreamRequest, Url, fetch, plan};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let net = Net::new(&NetConfig::default())?;
let link = Url::parse("https://media.example/show/master.m3u8")?;
let request = StreamRequest::new(link).header("Referer", "https://media.example/watch");

// What is behind the link? A master playlist lists qualities; pick one.
let media = match plan(&net, &request, &Limits::default()).await? {
    Plan::Media(media) => media.url,
    Plan::Master(master) => {
        let best = master.variants.iter().max_by_key(|variant| variant.bandwidth);
        best.ok_or("no variant")?.url.clone()
    }
};

// Every piece of it into a folder that belongs to this stream.
let request = StreamRequest::new(media).header("Referer", "https://media.example/watch");
let fetched = fetch(&net, &request, Path::new("show-720p"), &FetchOptions::default()).await?;

println!("{} segments, {:?}, {:?}", fetched.segments.len(), fetched.container, fetched.duration);
if let Some(init) = &fetched.init {
    println!("starts with {}", init.display());
}
# Ok(()) }
```

## What `plan` returns

`plan` fetches one playlist and says what it is.

- **A master playlist** comes back as plain data: every variant with its
  resolution, bandwidth, frame rate, codecs and the absolute link of its
  media playlist, and every audio track with its group, language, name,
  channel count and link. A variant names the audio group that goes with it;
  an audio track without a link is inside the variant's own segments.
- **A media playlist** comes back as just that, with its address. `fetch`
  reads it again.

Relative links are resolved against the playlist's address after redirects.
A playlist whose keys belong to a DRM system is not planned: it ends in
`StreamError::Drm`.

## What `fetch` returns

| Field | Meaning |
|---|---|
| `init` | The initialization section (`EXT-X-MAP`), when the stream has one |
| `segments` | Every segment, in playback order |
| `container` | `MpegTs`, `FragmentedMp4`, `WebM` or `Unknown`, read from the first bytes of the first piece |
| `duration` | The sum of the segments' durations |
| `discontinuities` | Indexes into `segments`: the first segment after each `EXT-X-DISCONTINUITY` |
| `bytes` | The size of all pieces together |

The files are named by this crate (`init.mp4`, `seg-000000.ts`, ...). Only
the extension is taken from a link, and only when it is short and plain.

## DASH

```rust,no_run
use std::path::Path;

use allmedia_net::{Net, NetConfig};
use allmedia_stream::{FetchOptions, Limits, StreamRequest, Url, dash};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let net = Net::new(&NetConfig::default())?;
let link = Url::parse("https://media.example/show/manifest.mpd")?;
let request = StreamRequest::new(link).identity("job 42");

let plan = dash::plan(&net, &request, &Limits::default()).await?;
let best = plan.tracks.iter().max_by_key(|track| track.bandwidth).ok_or("no track")?;
let options = FetchOptions::default();
let fetched = dash::fetch(&net, &request, &best.id, Path::new("show-v"), &options).await?;
println!("{} segments of {:?}", fetched.segments.len(), best.kind);
# Ok(()) }
```

A manifest keeps pictures and sound apart as a rule, so a video is two
fetches, each into a folder of its own. `dash::plan` says how long the stream
is, whether it is live, and which tracks there are: id, pictures or sound,
codecs, picture size, frame rate, bandwidth, channels, language, container and
about how many bytes. `dash::fetch` makes the promises `fetch` makes, with the
same options. One identity text serves all tracks of a stream.

Both read the manifest themselves. To ask for it once, read it with
`dash::DashManifest::read`: its `plan` is the same plan, its `check` says why a
track can't be fetched, and `dash::fetch_from` fetches a track by it. The
picture and the sound then go by the same answer, which a server that puts in
other adverts each time would not give twice.

**What a track is.** A track goes by the id of its `Representation`. When the
manifest has several periods, the id must be there exactly once in each of
them, always as pictures or always as sound. Anything else is not in the plan,
and fetching it ends in `StreamError::Track`, which says why. Also left out:
subtitles, preview pictures, tracks for fast forward, and tracks that depend
on another.

**Where the pieces are.** `SegmentTemplate` with numbers or a timeline,
`SegmentList`, `SegmentBase` and a plain `BaseURL` are all fetched. The whole
list of links is made and checked before the first piece is asked for; one bad
link ends the fetch with the segment's number.

- For `SegmentBase` the index in the file is read first, and the file comes in
  the pieces it lists. The index itself is not among them: it means nothing
  outside the file. When it cannot be used (not there, damaged, or not for a
  file of this size), the file comes whole, as one segment without an
  initialization section. If it did not come for a reason that may pass (the
  connection, 408, 429, or 5xx other than 501), that is done after the last
  retry, and only when the folder holds no pieces of the file: they would be
  lost for nothing. When it does, the fetch ends in `StreamError::Index`, and
  the next one carries on. A server that asks for a longer wait than the client
  sits out is not asked for the file either: that is
  `StreamError::RateLimited`.
- A `BaseURL` that leads to a folder brings a web page. That is refused by its
  content type.
- Numbered segments with nothing but a duration are counted from the length of
  the period, which manifests round up. A 404 for the very last one, after the
  usual retries, is therefore the end of the stream. A 404 for any other is an
  error.
- When a manifest names several servers (more than one `BaseURL`), only the
  first is used.

**In which encoding.** That of a byte order mark, else the `charset` in the
answer's `Content-Type`, else the one in the manifest's own XML declaration
(`<?xml version="1.0" encoding="ISO-8859-1"?>`), else UTF-8. All encodings that
browsers know are read. A name they do not know counts as none, in the header
(`charset=binary`) as in the declaration (EBCDIC, say, or UTF-7). With no name
that counts, what is not UTF-8 becomes `U+FFFD`. HLS playlists are always
UTF-8, as their standard says.

**Periods.** Their pieces come one after the other, and the first piece of each
later period is in `discontinuities`. `periods` says for each when it starts in
the whole stream, and what to add to the times in its pieces to get the time in
the whole stream: each period may have a clock of its own. `init` holds one initialization section
for all of them. If the periods name it at different addresses, each is
fetched and they are compared: when they differ, the fetch ends in
`StreamError::Unsupported`. So does a stream whose periods are a complete file
each.

Several periods may use one file, and say with `presentationTimeOffset` which
part of it they play. Then each period brings only the segments that play in it
(for more than a tenth of a second, as lengths are rounded). A segment that lies
across the border of two periods that follow each other in the media comes once,
with the first of them. One of which two periods play the same, all of it or up
to where both periods end, comes twice, because it is shown twice: an advert,
say. Anything else that would bring the same part of a file twice ends in
`StreamError::Unsupported` before the first segment is asked for, such as an
advert that ends earlier in the same segment the second time. A file that only
one period uses comes with all its index lists.

**Not fetched**: live manifests and those that do not say where the stream ends
(`StreamError::Live`), and tracks under any `ContentProtection`, of their own
or of the set, period or manifest around them (`StreamError::Drm`), which is
looked at before anything else in the manifest and before any segment is asked
for.

## Stopping and carrying on

The folder belongs to one stream. Besides the pieces it holds an empty
`stream.lock` and `stream.state`, a text file with one line per complete
piece:

```text
allmedia-stream 2
seg-000000.ts 564 9f3ac0d2e41b7a55
seg-000002.ts 940 0c11d6a09e3b2f84
```

The fields are the piece's file name, its size and its identity. A line is
added only after the piece has its final name. A fetch trusts a line only if
it is whole, the identity is the one the piece has now, and the file is there
with exactly that size; any other piece is downloaded again. So a file that
was deleted, cut short or grown by hand comes again, and a folder without its
state file proves nothing.

**What makes a piece the same piece.** Two qualities of one video often name
their segments alike, `720p/seg-0.ts` and `360p/seg-0.ts`, so a piece is
known by its place in the playlist, its whole link (host, path and query)
and its byte range. A folder with one quality's pieces is worth nothing to a
fetch of the other.

Links that are signed anew for every visit are other links by that rule, and
bring everything again: wasteful, never wrong. A caller who knows what the
stream is can say so:

```rust
use allmedia_stream::{StreamRequest, Url};

fn request(media: Url) -> StreamRequest {
    StreamRequest::new(media).identity("job 42, format hls-720")
}
```

Then a piece is known by its place, that text, the file name at the end of
its link and its byte range, and a fetch carries on after its links ran out.
In return the same text must always mean the same stream, the same content
at the same quality. The text is never sent; an empty one counts as none.

A state file with another version in its first line counts as no state file.

**A link from somewhere else.** A fetch does not look into the pieces it has.
Before that text is given for a link that nobody can vouch for, `holds` (and
`dash::holds`) tells whether it leads to the stream in the folder: all pieces
there have to be in the new playlist, at the same places, and the ends of two of
them, up to 64 KiB each, have to be the same bytes at the server. A piece under
AES-128 is decrypted for that. It asks for the playlist and those two pieces, and
changes nothing on disk.

`FetchOptions::cancel` stops a fetch within moments, also in the middle of a
piece. It ends with `StreamError::Cancelled` once all its disk work has
ended: the folder then holds the recorded pieces, the beginnings described
below, the files that list them and nothing else, and can be fetched into again
or deleted. Dropping the future stops a fetch too, but nobody waits for the
disk work then.

**The beginning of a piece.** What a cancelled or failed fetch has of the
pieces it was in the middle of stays too, if there is a way to go on from it:
the server sends parts of files (it answered with 206, or said
`Accept-Ranges: bytes`), told the length, did not pack the answer, and named
the file by a strong `ETag` or a `Last-Modified`. `stream.parts` lists these
beginnings. The next fetch asks for the rest alone, with `If-Range`. If the file
is another one by now, or the server sends all of it after all, the piece
starts over, and that costs no retry. Some servers don't know `If-Range`, so
the answer itself has to bear out that the file is the same: by its size, and by
the same `ETag` or date. Only the date may be missing if the size is right. Of an encrypted piece the encrypted bytes
are kept, and all of it is decrypted at the end, once its key is there. If the
key does not come, or the fetch is stopped while it waits for it, the whole
encrypted piece stays, whatever the server says about its files, and the next
fetch asks for the key alone. A piece that is stopped while it is being
decrypted starts over. While a fetch runs, what has come of a piece
that takes long is synced and noted there too, every `FetchOptions::sync_every`
(two seconds): a process that is killed loses no more than that.

`kept` says how much is in a folder, without a fetch: after a kill, for
instance.

A fetch that ends with next to nothing, whether it was cancelled, dropped or
failed, leaves nothing. That is one without a complete segment (an
initialization section alone does not count), with less than 64 KiB of
beginnings, and which did not go on from the beginnings of an earlier one: at a
slow limit, many short runs still get to the end. It removes its files again, and every folder it
created. A folder that was there before stays. There are two exceptions:

- When several fetches start on a missing folder at the same moment and none
  of them brings a piece, the folder may stay, empty and unlocked. One of them
  created it and another held it last, and that one cannot tell it from a
  folder that was there before.
- When the folder holds the pieces of another stream, or of this one under
  other links and without an identity text, the fetch gives them up as soon as
  it has the folder: the state file starts anew without them. If it then ends
  early, their files stay, but nothing says any more that they are complete,
  and a fetch of that other stream downloads them again.

One fetch at a time writes into a folder, across all processes: it holds a
system lock on `stream.lock` until its last disk work has ended. Another
fetch waits for it, ten seconds unless `FetchOptions::folder_wait` says
otherwise, and then ends with `StreamError::Busy`. One that was just dropped
needs a moment of that, or seconds on a busy disk. On a file system that
cannot lock, such as a network mount without a lock service, this protection
is missing.

## When pieces fail

| What happens | What the fetch does |
|---|---|
| No answer, a timeout, 408, 429, 5xx | The client retries the request itself (`NetConfig::retry`) |
| 429 or 503 after that | As long as anything arrives, one worker asks again for all that were turned away, after 250 ms, then twice as long each time. Once nothing does, three such tries in a row are the end for the whole fetch: `StreamError::RateLimited` without a wait for 429, `StreamError::Piece` for 503. With six workers that is 32 requests |
| A server asks with `Retry-After` for a longer wait than the client sits out (30 seconds by default) | It is not asked again before that. A worker that gets pieces from it goes on, also with the pieces the others were refused, and the others rest. When nobody gets anything any more, the fetch ends with `StreamError::RateLimited`, which has the rest of the wait |
| Any other failure: a status such as 404, an answer that is not 200 or 206, a connection that breaks, a body that stops short or has no bytes at all | What is missing of the piece is asked for again, `piece_retries` times in a row (6 by default), waiting 250 ms, then twice as long each time. A try that brought more of the piece than there was begins the count anew. With the client's own retries that bridges more than half a minute without a server |
| The server is there and has no such piece: 404 or another final status, an answer without a byte | The same, three times at most |
| A key server turns the request away with 429 or 503, or asks for a long wait | As for a piece. What has arrived waits on the disk for its key |
| A key does not come: no answer, a proxy that fails, 408, another 5xx | It is asked for again as often as a piece is, and the piece waits on the disk. Any other answer, and a proxy that wants a login, is final |
| The index of a DASH file still missing after the same retries | The file is fetched whole, or `StreamError::Index`: see [DASH](#dash) |
| Still missing after the retries | `StreamError::Piece` with the piece's number, the number of tries and the last cause |
| 401, 403 or 410, for the playlist or a piece | `StreamError::Expired` at once, with no retry. Look the stream up again and fetch into the same folder, with the same identity text as before. The error has the server's answer, with the link that was refused |
| A server that breaks the rules (see the limits) | `StreamError::Piece` after one try |

A failed or cancelled fetch keeps the complete pieces for the next one, and the
[beginnings](#stopping-and-carrying-on) of others.

## Progress, and what a fetch shares with others

**The size.** A stream does not say how large it is. `Progress::total` is
worked out from the playing time: the bytes per second of the pieces whose size
is known, times the seconds of the others. The size of a piece is known as soon
as its answer begins. The stated bandwidth (`FetchOptions::bandwidth`, or the
manifest's) weighs as much as one piece. By itself it is no size, because it is
most often the peak: `total` is `None` until the size of a segment is known.
`Progress::estimated` is set until the size of the last piece is known.
`Sizes` is the same sum for other uses. `bytes` counts everything that has
arrived, `kept` only what a crash would leave.

**The speed limit.** `FetchOptions::throttle` is asked for everything: the
playlist or manifest, the index, and at most 16 KiB of a piece at a time,
before they are counted or written. So there is never more than it has let
through. Only a fetch that is stopped keeps the 16 KiB that each connection was
waiting for.

**Connections.** Fetches that are given clones of one `Connections` never have
more requests open than that allows, all together. Without it each fetch has
`FetchOptions::parallel`.

**Room on the disk.** `FetchOptions::room` is asked before the first piece, and
again when the estimate has grown by a fiftieth and 1 MiB. While less than a
tenth of the playing time is measured, half of what is only guessed counts: a
bandwidth is often stated too high, and a download that fits must not be
refused for it. A refusal is `StreamError::NoRoom`.

## Not yet, and never

- **Live streams** (no `EXT-X-ENDLIST`): `StreamError::Live`, "live streams
  aren't supported yet".
- **Encrypted streams** (`METHOD=AES-128`): `StreamError::Encrypted`,
  "encrypted streams aren't supported yet", unless a `Decryptor` is given.
- **DRM** (FairPlay, Widevine, PlayReady, sample encryption, any key format
  that is not the plain one): `StreamError::Drm`, always. A decryptor is
  never handed such a stream.
- A playlist whose initialization section changes part way through:
  `StreamError::Unsupported`.

`aes::Aes128` decrypts ordinary HLS encryption (`METHOD=AES-128`): it is a
`Decryptor` to put into `FetchOptions::decryptor`.

`Decryptor` is the one place where decryption plugs in. It is called
for every encrypted piece, after the piece is complete under its temporary
name and before the rename, first to get the key (`prepare`) and then to
decrypt (`decrypt`), with the key's link, the IV (the key tag's own,
or the segment's media sequence number when the tag has none) and the
sequence number. It replaces the content of the file. The fetch itself never
asks for a key.

## Limits

Everything a server can make a fetch do is bounded. `Limits` holds the
numbers; these are the defaults.

| What | Limit | Past it |
|---|---|---|
| Playlist or manifest text | 16 MiB (`max_playlist_bytes`), counted as it is read, whatever the server declares; a manifest in another encoding than UTF-8 is counted again as the text it makes | `PlaylistTooLarge` |
| One link: the playlist's address, as given and after redirects, a piece's, and that of a piece's key | 8 KiB (`max_link_bytes`) | `LinkTooLong` |
| One link as it stands in the playlist's text | the same 8 KiB, before the playlist is parsed | `PlaylistLinkTooLong` |
| The memory an HLS playlist's text and its links take, each link written out in full | 64 MiB (`max_resolved_bytes`), counted from the text before it is parsed | `LinksTooLarge` |
| Segments in a media playlist | 100 000 (`max_segments`) | `TooManySegments` |
| The segments of a DASH track and their links, all periods together | the same `max_segments` and `max_resolved_bytes`; each link counts twice its length | `TooManySegments`, `LinksTooLarge` |
| The memory a manifest takes beside its elements and attributes: its text, what is copied out of it, the links of all representations, lists and timelines | `max_resolved_bytes`, counted as it is read | `LinksTooLarge` |
| Elements, their attributes, depth and entries of a manifest | the parser's own limits: 500 000, 1 000 000, 64 and 10 000 | `Manifest` |
| The index of a DASH file | 4 MiB | the file is fetched whole |
| Entries in a master playlist | 10 000 (the parser's own limit) | `Playlist` |
| One piece | 4 GiB (`max_piece_bytes`); for a byte-range piece also never more than its range says | `Piece` with `TooLarge`: the download stops before the extra bytes reach the disk |
| The whole stream | none by default (`max_total_bytes`) | `TooLarge` |
| Requests at the same time | 6 (`FetchOptions::parallel`), those of `FetchOptions::connections`, and the client's limit per host | they wait |
| Tries for one piece in a row that bring nothing new | 7 (`piece_retries` + 1), each with at most the client's redirects (10) | `Piece` |

**Memory.** A playlist's links are kept as full addresses, so `seg-0.ts` at
an address of 8000 bytes costs 8000 bytes, once for every segment.
`max_resolved_bytes` bounds that product. It counts the text twice (titles
and names are copied out of it) and, for every line with a link (a segment,
`EXT-X-MAP`, `EXT-X-KEY`, `EXT-X-MEDIA` and the like), twice the address
without its query and the link, because a text that grows gets up to twice
the room it needs. A full link that is kept as written counts once. An
international host name can become four times as long when it is written in
letters and digits, so a link that names a host is measured, not guessed.
100 000 segments pass with an address of up to about 300 bytes.

`tests/memory.rs` builds playlists that use the default limits up in
fourteen different ways and has each read in a process of its own: measured
on macOS on 2026-12-25, in debug and release builds, the whole process
stayed below 125 MB for a plan and below 150 MB for a fetch up to its first
piece. The test fails at 220 MB.

For DASH, `max_resolved_bytes` counts twice. First, while a manifest is read:
its text, whatever is copied out of it, and all that is made from it. Elements
and attributes have limits of their own and come to 32 MB at most. Then, once
text and elements are gone, for the links of the one track that is fetched. So
the worst manifest is one that uses up all three. In another encoding than
UTF-8 a text can be three times as long as what the server sent. It has to keep
to `max_playlist_bytes` like any other.

The test reads thirty manifests that use up one of the limits or several at
once, measured on macOS on 2026-12-26 in debug and release builds. The whole
process stayed below 130 MB for a plan and below 200 MB for a fetch; the test
fails at 220 MB. The most is taken by a manifest of the full 16 MiB that also
has as many elements and attributes as the parser reads, and whose other tracks
are large as well: they are still there while the 100 000 links of the track
are written out. With three long timelines beside the track, 7 579 more
representations with long names and a text that is not in UTF-8 it is 195 MB,
and 128 MB for the plan. The others take 167 MB at most. A hundred more, varied
in what fills them and in how long their texts are, stayed at 188 MB. What is
refused can take as much as a plan, because the refusal may come last: 126 MB
when the links come to too much, and 131 MB when the last template of such a
manifest has no `media`. A text that is too long once it is read takes 84 MB,
too many periods 70 MB, and nothing but attributes 52 MB.

A day in two-second segments has 43 200 entries in a timeline, with two or
three attributes on each: pictures, sound and a second language use a quarter
of the elements and at most two fifths of the attributes.

A whole-file piece must be answered with status 200 and at least one byte.
Another status that is no error (204, say) and an empty body are failed
tries like any other, and nothing empty is ever kept as a piece.

A byte-range piece must be answered with status 206 and a `Content-Range`
for exactly the bytes asked for (or with status 200 and the whole file, when
the range is the whole file). Other bytes, an unnamed part or the whole file
in place of a part end the piece after one try.

Links must be `http` or `https`: the playlist's own, and every piece's.

**Another host.** Pieces may live on another host than the playlist, and
either may redirect to one. The caller's headers were given for the origin
(scheme, host and port) of the link passed in. A request for a link in a
playlist that is on another one carries only those a browser sends to every
host: `Referer`, `Origin`, `User-Agent`, `Accept` and `Accept-Language`. Many
hosts give pieces to visitors of the right page only, so without these a stream
that plays in the browser could not be fetched. This holds whoever gave them. A
redirect to another origin leaves these behind as well, and a redirect back does
not bring any of them back. The size limits hold whichever host answers.

## Progress and speed

- `FetchOptions::progress` is called with the pieces done, the pieces in
  total and the bytes so far: once at the start (with what an earlier fetch
  left), after every piece, and about ten times a second while bytes arrive.
- `FetchOptions::throttle` takes a `Throttle`: a small trait with an async
  `consume(bytes)`, called for every chunk before it is written. Sleep in it
  to share one speed limit with other downloads.

## Try it

```text
cargo run -p allmedia-stream --example hls-serve
cargo run -p allmedia-stream --example hls-get -- http://127.0.0.1:<port>/master.m3u8 target/hls-get
```

`hls-serve` serves a small made-up stream on this machine and prints its
links. `hls-get` takes a playlist link and a folder; run it a second time
into the same folder and it asks for nothing but the playlist.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
