# allmedia-extractors

Site extractors for [`allmedia-extract`](../allmedia-extract). Each one is
written from scratch, in a file of its own under [`src`](src).

Everything is read as a visitor who is not signed in. Where a site says that a
post only opens after signing in, the answer is "this media requires signing
in".

| Site | Extractor | What works | What is refused or not there yet |
|---|---|---|---|
| Bluesky | `bluesky` | Posts: videos (also the uploaded file), pictures, links to other sites, media in a quoted post | Profiles, feeds and lists, not yet; subtitles that only the stream lists, not yet; posts of authors who only want signed-in viewers |
| Dropbox | `dropbox` | Shared files; shared folders, as one zip | Links with a password; links switched off for too much traffic |
| Google Drive | `gdrive` | Shared files, also large ones behind the "can't scan for viruses" page; shared folders | Google documents, sheets and slides, which are no files; private files and folders; files over their download limit |
| GitHub | `github` | Release files, whole releases, source archives | Private repositories; repositories, lists of releases, folders, file pages and issues, which are named as such |
| GitLab | `gitlab` | On gitlab.com: release files, whole releases, source archives, package files, files of CI jobs | GitLab on other servers; private projects; projects, lists of releases, folders, file pages and issues, which are named as such |
| Instagram | `instagram` | Public posts, reels and carousels, share links | Profiles, not yet; stories and highlights, which need signing in |
| MediaFire | `mediafire` | Files; public folders | Private folders; files with a password; files MediaFire holds back |
| OneDrive | `onedrive` | Files anyone with the link can open, on OneDrive and SharePoint; shared folders on a personal OneDrive | Folders on SharePoint and OneDrive for work or school, not yet: they only open with a cookie from the share link, which the client doesn't keep; OneNote notebooks, not yet; links for people who have access already |
| Pinterest | `pinterest` | Pins: videos, pictures, stories and carousels; `pin.it` links | Boards, profiles and ideas pages, not yet; links whose id starts with `e1_` |
| Reddit | `reddit` | Posts: videos, GIFs, pictures, galleries, links to other sites; `v.redd.it` and share links | Listings (communities, users, search), not yet; private, quarantined and banned communities |
| TikTok | `tiktok` | Videos, short links and embeds | Photo posts, profiles, tags, music pages, searches and live rooms, not yet; private and age-restricted videos |
| Twitch | `twitch` | Nothing yet | Channels, videos, clips, collections and categories, which are named as such, without a request |
| X | `x` | Posts: videos, GIFs, pictures, one item of a post, media in a quoted post | Profiles, broadcasts and Spaces, not yet; age-restricted posts |
| YouTube | `youtube` | Links to videos, Shorts, live streams, playlists, channels and searches are recognised, and a video that can't be watched is answered with the reason | **No downloads yet**, and none of protected videos. Other pages, such as posts and clips, are not recognised |
| Streaming services | `streaming` | Nothing, on purpose | Services whose films, series and songs are DRM-protected (Netflix, Disney+, Prime Video, also on Amazon's shops, Spotify, Apple Music, TIDAL, Deezer, Amazon Music and others): answered with "DRM-protected", without a request. Podcasts and videos of the music services, not yet |

A link that belongs to none of them goes to the generic extractor of
`allmedia-extract`, which takes direct media links, manifests, and pages that
describe their media in standard markup.

## Shared folders

A shared folder on Google Drive, MediaFire or a personal OneDrive becomes a
list with the folder's name, and a link to each file with the file's name. So
does a release on GitHub or GitLab. A file is only looked at when its own turn
comes, so one with a password is in the list and refused later.

Files in folders inside come after those of the folder itself, in the same
list. A list ends at 1000 files, at five folders below the one that was
shared, and after opening 200 folders. Where that leaves something out, or a
folder inside is closed, or something in it is no file, the title of the list
says so: "Recordings (first 1000 files)".

## Streams

A video on Bluesky, Pinterest, Reddit or X can be a stream, a plain file, or
both. The stream's manifest is read, and each quality in it is a format of its
own beside the files, with its size, codecs and bitrate. A quality is left out
where a file has it in the same size and with its sound, because a file
downloads better.

A video without sound, or whose sound is a track of its own, has the note "no
sound", on every site. Sound tracks often share one name: they show the bitrate,
the codec or the channels that the manifest or its links state, and the name of
their group where nothing else differs. Nothing is asked for that, and nothing
is guessed. A bitrate that the manifest states for a track counts. Where one is
only read from a name or a link, and another track of the language has none, it is
in the note: it must not make the track look better than the one without.

The bitrate of a video whose sound is a track of its own is that of the picture.
A manifest states both together, and a download of the two would count the sound
twice.

Sites don't always say how big the picture in a file is. The best file is then
asked itself: a small part of an MP4 tells. These looks take five seconds at
most for all videos of a post, and none is repeated: the size is a detail. A
file whose size stays unknown hides no quality, and is not the default beside
one whose size is known.

The sound of a post on TikTok is a clip that other videos can use. It can be
shorter than the video, and its note says so. It is never taken for the video's
own sound, which is in every file.

## Protected media

Protected media is never downloaded. Where a site or a stream says that it is
under DRM, that is the answer.

In a post with several items, a protected video is left out. The title of the
list says so: "Paper boat (without 1 protected video)".

## Posts with several items

A post with several pictures or videos becomes a list. One video that the site
doesn't give, or whose server fails, doesn't fail the others: it is left out,
and the title of the list says so. The list itself says which one is missing and
why (`Playlist::left_out`), so that a download of it doesn't take it for gone.
Only when a server asks us to slow down is that the answer for the whole post.

A server that is down is not asked again and again. After one video failed there
without an answer or with a 5xx, the others are asked for once each, and after
two in a row not at all.

A download that goes on later finds its video in the list by its id. So the id
says which video it is, and not where it stands: it is made of the post's id
and the site's own id of the video, or the path of its file where the site
gives none. The others may come, go and change places.

## Values that can change

What a site changes now and then (a query id, an address, a word on a page) is
read from the `PatchSet`, with a default in the source. All these values are
listed in [`src/names.rs`](src/names.rs), and an extractor can only read with a
name from there. `patch_names` gives out the list, for whoever writes a patch.

## Use

```rust
use allmedia_extractors::registry;

let registry = registry(); // every site here, plus the generic fallback
```

Offline tests run with `cargo test`. Tests against the live sites are
ignored by default:

```sh
cargo test -p allmedia-extractors -- --ignored
```
