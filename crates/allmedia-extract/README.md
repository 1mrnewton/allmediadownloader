# allmedia-extract

A framework for media extractors: code that turns a link to a page into the
media files behind it.

- **`Extractor`**: the contract a site implements (`id`, `matches`, `refuses`, `extract`).
  **`Registry`** routes a link to the right extractor and follows hand-offs
  between sites (an embedded player, a short link), with loop protection.
- **`Selector`**: picks formats with a small selector language. Pure logic,
  no I/O, usable on its own.

  ```text
  bv*+ba/b/bv                 best video + best audio, else best single file,
                              else the best silent video (the default)
  bv*[res<=1080]+ba/b         best video at most 1080p, with sound
  bv[ext=mp4]+ba[ext=m4a]     MP4 video with M4A audio
  ba[filesize<20M]            best audio under 20 MB
  ```

  `res` is the short side of the frame, so it reads the same for portrait and
  landscape video; `height` and `width` are the frame's own. `+` pairs a video
  and an audio-only format, in either order. If the video already has sound it
  is picked alone, never merged with another track.

  `Preset` (`Best`, `MaxHeight(h)`, `Compatible`, `Audio`) covers the usual choices.
- **`Generic`**: the fallback extractor. Handles direct media links and pages
  that describe their media with Open Graph, Twitter cards, JSON-LD or HTML5
  `<video>`/`<audio>` tags, plus HLS/DASH manifests linked from the page.
  Several videos on a page are a playlist with an entry for each. Several
  files of one video are its formats, worst to best: by the sound, sizes and
  codecs the page states for them, or else the first one named is the best.
  Between equals the selector prefers MP4, wherever it stands. The one that
  would be downloaded is looked at, and when it is gone (404, 410, no such
  server) the next takes its place. A reply that the
  server marks as an attachment is a file to save, even if it is HTML, and a
  link that ends like a file but brings a page is asked for once more as a
  file.
- **`manifest`**: turns an HLS playlist or a DASH manifest into ordinary
  formats, one for each quality and each sound track, with ids that stay the
  same when the links are signed anew. `read` fetches the manifest;
  `hls_formats` and `dash_formats` work on a parsed one. What is under DRM is
  left out, and with every picture of a DASH manifest so is its sound.
  Subtitle tracks are left out too: they are neither video nor sound.
- **`html`** and **`util`**: tolerant tag/attribute/`<meta>` reading, entity
  decoding, ISO 8601 durations, MIME and extension helpers.
- **`PatchSet`**: site constants that change over time, read with a
  compiled-in default so they can be updated without a rebuild.

DRM-protected media is never downloaded; extractors report it as
`ExtractError::Drm`. A failure behind a link, such as that of an embedded
player, names the link first (`ExtractError::Elsewhere`); `reason` gives the
failure itself.

```rust
use allmedia_extract::{ExtractCx, Extraction, Generic, Registry, Selector, Url};
use allmedia_net::{Net, NetConfig};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let mut registry = Registry::new();
registry.set_fallback(Generic);
let cx = ExtractCx::new(Net::new(&NetConfig::default())?);

let url = Url::parse("https://example.com/video-page")?;
if let Extraction::Media(info) = registry.extract(&cx, &url).await? {
    let pick = Selector::parse("bv*+ba/b/bv")?.select(&info.formats, info.duration_ms);
    println!("{}: {pick:?}", info.title);
}
# Ok(()) }
```

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
