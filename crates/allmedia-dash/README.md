# allmedia-dash

A DASH manifest parser: the text of an `.mpd` in, typed data out. Written from
ISO/IEC 23009-1.

- **No I/O, no async.** You fetch the manifest; this crate reads its text. It
  works the same in sync code, in any async runtime and in WASM. The only
  dependency is `url`; the XML is read by a small reader of its own.
- **Periods, adaptation sets, representations**: every encoding with its
  bandwidth, size, frame rate, codecs, language and channels, filled in from
  the levels above it.
- **One list of links for every way of addressing**: a single file,
  `SegmentBase`, `SegmentList`, and `SegmentTemplate` by number or by
  `SegmentTimeline`. Links are resolved against the manifest's own URL and the
  `BaseURL`s on the way, and made one at a time as you ask for them.
- **The index inside a file**: `read_sidx` turns a `sidx` box into byte
  ranges, so a stream that is one file can be fetched in pieces.
- **Protection is one call**: clear, or DRM with the system named. This crate
  decrypts nothing.
- **Built for text you do not trust**: it never panics, never sizes an
  allocation from a number in the text, and stops at limits you can set.

## Qualities and segments

```rust
use allmedia_dash::{Protection, Url, parse};

let text = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT10S">
  <BaseURL>https://cdn.example/show/</BaseURL>
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <SegmentTemplate timescale="1000" initialization="$RepresentationID$/init.mp4"
          media="$RepresentationID$/$Time$.m4s">
        <SegmentTimeline><S t="0" d="4000" r="1"/><S d="2000"/></SegmentTimeline>
      </SegmentTemplate>
      <Representation id="720p" bandwidth="2800000" width="1280" height="720" codecs="avc1.64001f"/>
      <Representation id="360p" bandwidth="900000" width="640" height="360" codecs="avc1.4d401e"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
let manifest = parse(text, &Url::parse("https://media.example/show.mpd")?)?;

match manifest.protection() {
    Protection::Clear => println!("not encrypted"),
    Protection::Drm(system) => println!("DRM-protected ({system}): cannot be downloaded"),
}
for period in &manifest.periods {
    for set in &period.adaptation_sets {
        for quality in &set.representations {
            println!("{:?} {:?} {:?}", quality.id, quality.height, quality.bandwidth);
        }
    }
}

let quality = &manifest.periods[0].adaptation_sets[0].representations[0];
let segments = quality.segments()?;
println!("{} segments", segments.len());
if let Some(init) = segments.initialization() {
    println!("first {}", init.url); // https://cdn.example/show/720p/init.mp4
}
for segment in segments {
    let segment = segment?;
    println!("then {} {:?} {:?}", segment.url, segment.byte_range, segment.duration);
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

The initialization section and the segments, written one after the other, make
up the file. A manifest with several periods has a list for each.

## One file, in pieces

For `SegmentBase` the manifest only says where in the media file its index is.
`segments()` gives the whole file as one piece. To cut it up, fetch the index
first:

```rust
use allmedia_dash::{Addressing, Representation, read_sidx};

fn pieces(quality: &Representation, fetch: impl Fn(&str, u64, u64) -> Vec<u8>)
    -> Result<(), Box<dyn std::error::Error>>
{
    let Addressing::SegmentBase(file) = &quality.addressing else {
        return Ok(());
    };
    let Some(range) = file.index_range else {
        return Ok(()); // no index: the file is fetched whole
    };
    let bytes = fetch(file.url.as_str(), range.offset, range.length);
    let index = read_sidx(&bytes, range.offset)?;
    for segment in file.segments(&index)? {
        println!("{:?}", segment?.byte_range);
    }
    Ok(())
}
```

An index this crate cannot use (the `Cues` of a WebM file, an index of further
indexes) is an `IndexError`. The file can still be fetched whole.

## Live streams

A live manifest is read like any other, and `Manifest::is_live` says that it is
one. A `SegmentTimeline` lists the segments there are at the moment. Numbered
segments without a known end cannot be counted, and `segments()` answers with
`DashError::UnknownEnd`.

## What is refused, and what is let through

Real manifests are sloppy, so the parser is strict only where a mistake would
end in wrong bytes on disk. This is every refusal of `parse`. Each is a
`DashError` that names the line, except where no single line is at fault.

- **Not a manifest**: no `MPD` element at the root; no `Period`.
- **XML**: tags that do not match or do not end; an attribute without a value
  in quotes, written twice, or with a `<` in it; an entity that is not one of
  the five named ones or a character number; a `DOCTYPE` or another
  declaration.
- **`xlink:href`** on a `Period`, `AdaptationSet`, `SegmentList` or
  `SegmentTimeline`: the element is in another document. (The one link that
  stands for nothing, `urn:mpeg:dash:resolve-to-zero:2013`, is followed: the
  element is left out.)
- **Times**: a `mediaPresentationDuration`, or a `start` or `duration` of a
  `Period`, that is not an ISO 8601 duration, or counts years or months.
- **Links**: a `BaseURL`, an initialization section or a template's first
  segment that cannot be resolved; a link longer than 8192 bytes
  (`Limits::MAX_LINK_BYTES`); an initialization section or a template's first
  segment whose link leads back to the manifest itself.
- **No place**: a representation, a `SegmentURL` or an `Initialization` that
  has neither a link of its own nor a `BaseURL` anywhere above it, or whose
  `BaseURL` leads back to the manifest itself.
- **Segments in general**: two of `SegmentBase`, `SegmentList` and
  `SegmentTemplate` in one element; a `timescale`, `duration`, `startNumber`,
  `endNumber` or `presentationTimeOffset` that is not a whole number; a
  `timescale` or `duration` of 0; times and numbers that run past 64 bits.
- **`Initialization` and `SegmentURL`**: a byte range that is not
  `first-last`; a `SegmentURL` with neither `media` nor `mediaRange` among
  others; outside a `SegmentBase`, an `Initialization` with neither
  `sourceURL` nor `range`, or one that is the whole file the first segment of a
  `SegmentList` is a part of, or the other way round. (A list of one segment
  that is the whole file is let through: the file holds the section, which is
  then not listed beside it. The same goes for a template with one segment. In
  a longer template such a segment is an error in the list.)
- **`SegmentTemplate`**: no `media`; a placeholder that is not known, has no
  partner `$`, or a format other than `%0Nd` with 32 digits at most;
  `$RepresentationID$` or `$Bandwidth$` where the representation has none;
  `$Number$` or `$Time$` in `initialization`; the same link for several
  segments, or links that differ only after a `#`; `$Time$` with no times, or
  with a fixed duration and a `presentationTimeOffset`.
- **`SegmentTimeline`**: an `S` without `d`; a `t`, `d`, `r` or `n` that is
  not a whole number; a `d` of 0 that repeats; a negative `r` when the next
  `S` has no `t` or does not start later.
- **Size**: more than `Limits::max_segments` segments in one representation
  (100 000 unless you say otherwise); more than `Limits::max_entries` periods,
  adaptation sets and representations together (10 000); a text that takes more
  than `Limits::max_resolved_bytes` of memory (64 MiB) together with all that is
  copied out of it or made from it, links above all; more than
  `Limits::max_elements` XML elements (500 000), or nested deeper than
  `Limits::max_depth` (64); more than `Limits::max_attributes` attributes on all
  of them together (1 000 000), or more than 128 on one; an attribute longer
  than `Limits::max_attribute_bytes` (65 536), or one whose name, or the space
  around its `=`, is longer than 255 bytes (`Limits::MAX_NAME_BYTES`).

`segments()` adds one: a list that goes on to the end of a period with no known
end. An item of the list is an error when its link cannot be resolved, is too
long or leads back to the manifest, and when the segment and the initialization
section are the same file and not two parts of it.

Everything else is let through:

- **Read as if it were right**: a byte-order mark; any namespace prefix, or
  none; a bare `&` in a link; elements and attributes this crate does not
  know; anything after the end of the `MPD` element.
- **Read as absent**: descriptive values that are missing or malformed (a
  `bandwidth` that is not a number) or far too long to mean anything (more than
  1024 bytes, more than 16 codecs); an empty `BaseURL`; an `indexRange` that
  cannot be read: the file is then fetched whole.
- **The first of several**: `BaseURL`s side by side, which are the same files
  on other servers. A `SegmentTimeline` beside a `duration` is the one that
  counts.

With a fixed segment duration the number of segments is the length of the
period divided by it, rounded up, as the standard says. A manifest that rounds
its own length up can therefore announce one segment more than there is.
`SegmentTemplate::last_may_be_missing` says when that is possible.

## How much memory it takes

A text is read into a tree first, and the manifest is made from that. The two
largest things in it are bounded by number, `Limits::max_elements` and
`Limits::max_attributes`. An element takes 32 bytes and an attribute 16: where
in the text they are, and no copy. With both limits used up that is
500 000 × 32 + 1 000 000 × 16 bytes, 32 MB. The tree goes when the manifest is
made.

Everything else counts against `Limits::max_resolved_bytes`, 64 MiB: the text
itself, what is copied out of it, and the manifest that is made from it. Names
and values stay in the text, except values with an `&` in them and text around
a comment. Of the manifest the links count, each written out in full, the
entries of lists and timelines, and the descriptions. A text that grows while
it is put together counts twice, because it gets up to twice the room it needs,
a short one counts with the 16 bytes that are the least a piece of memory has,
and a list with all the entries it has room for. So a manifest takes about
100 MB at most at the default limits, the tree included.

Long manifests stay well below that. A day in two-second segments is 43 200
`S` elements in a `SegmentTimeline`. With `t` and `d` on each, pictures, sound
and a second language come to 130 000 elements and 259 000 attributes, 8 MB,
and count as 13 MB against the 64 MiB. Eleven such timelines fit in one
manifest, or seven with an `r` on every `S` as well. Representations usually
share the timeline of their adaptation set.

## Protection

Any `ContentProtection` element means DRM. Widevine, PlayReady and FairPlay are
named from their UUIDs; the generic `mp4protection` scheme alone is reported as
`common encryption`, and any other scheme by its own name. It counts for the
element it stands in and everything inside, so clear sound beside protected
pictures is reported as clear, and the manifest as a whole as protected.

Key ids, `pssh` data and licence links are not in the result.

`protection(text)` answers this one question for a manifest that `parse`
refuses for another reason. `parse_or_refusal` answers it along with the
refusal, so that the text is not read a second time.

## Try it

```text
cargo run -p allmedia-dash --example dash-info -- manifest.mpd https://media.example/show/manifest.mpd
```

prints the qualities of a manifest, how many segments each has, and the first
and the last link.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
