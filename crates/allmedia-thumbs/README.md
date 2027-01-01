# allmedia-thumbs

Turns the link of a thumbnail into a local file: fetches the picture, checks it,
and keeps it in a folder with a cap. For the core of All Media Downloader, which
hands the file to the window. Nothing is decoded or scaled here.

```rust
use allmedia_net::{Net, NetConfig, Url};
use allmedia_thumbs::{Limits, ThumbRequest, Thumbs, is_local};

# async fn run(page: Url, picture: Url) -> Result<(), Box<dyn std::error::Error>> {
let net = Net::new(&NetConfig::default())?;
let thumbs = Thumbs::new(net, "/path/to/thumbnails", Limits::default())?;

// At the start of the app: what is there already, without asking anybody.
if let Some(thumb) = thumbs.cached(&picture) {
    println!("{} is {} x {}", thumb.path.display(), thumb.width, thumb.height);
}

// From the folder, or else from the server.
let request = ThumbRequest {
    headers: vec![("Referer".into(), page.to_string())],
    page_is_local: is_local(&page),
    ..ThumbRequest::new(picture)
};
match thumbs.get(request).await {
    Ok(Some(thumb)) => println!("show {}", thumb.path.display()),
    Ok(None) => println!("there is no picture"),
    Err(e) => println!("not known, perhaps later: {e}"),
}
# Ok(()) }
```

## What `get` answers

| Answer | Means | The server is asked again |
|---|---|---|
| `Ok(Some(thumb))` | The file is there. It can go when room is needed: then ask again. | when the file is gone |
| `Ok(None)` | No picture that can be used. | after an hour (404, 410, not a picture, too large, not allowed), or 5 minutes (another status, too slow, perhaps cut on the way) |
| `Err(Error::Network)` | No reply, or half of one. This machine may be offline. | after 30 seconds |
| `Err(Error::Folder)` | The folder can't be written. | after 30 seconds |

`Retry-After` counts if it is longer than the 5 minutes, up to an hour. All this
is remembered in memory only, and `clear` forgets it. So `get` can be called as
often as the caller likes. Calls for one link share one request. A link with a new
signature counts as another link here, because the server may refuse one and
answer the other.

## What is refused

The picture comes from a stranger, and the window decodes the whole file.

- **Size:** more than 2 MiB. No more than that is read. 20 seconds for one
  picture, redirects included; 4 at once, 2 from one host. The time a picture waits
  for others, or for downloads that fill its host up, does not count.
- **Format:** everything but JPEG, PNG, WebP and GIF, told by the first bytes. What
  the server calls it does not count. The window reads any file it does not know
  as SVG, so a file that is none of the four must not get there.
- **Half a file:** one that stops before its end, also if that is all the server
  has. When a server does not say how long a file is, nothing else tells that it
  was cut on the way.
- **Points:** more than 4096 on a side, more than 16 million together. The points
  of all frames of an animation count, because the window keeps every frame as a
  whole picture. A GIF of 2 MiB has room for more than 100,000 frames, and each
  could cost 64 MB. A file whose parts name different sizes is refused.
- **Place:** a page on the internet can't name a picture in the user's network or
  on this machine, neither directly nor by a redirect nor by a host name that
  stands for such an address. No request is sent there. The rule is `is_private`
  of `allmedia-net`; a name is judged when the connection is opened. Only a page
  that is there itself (`page_is_local`) may do that. For a private address in the
  link the answer is `Ok(None)`. For a name that stands for one it is
  `Err(Error::Network)`, because that can pass: a public Wi-Fi often gives every
  name its own address until one has logged in.

Through a proxy, names are looked up by the proxy. Then only links with a private
address or a name like `localhost`, `router` or `nas.local` are recognised.

Headers of the request go to the link's own origin. After a redirect to another
one none of them is sent any more, also not on the way back.

## The folder

A file is called `<hash>-<width>x<height>.<format>`. The link is written nowhere,
neither in the folder nor in the log.

**What is hashed.** The whole link, as SHA-256. With the path alone, a picture
would keep its file when a site signs its link anew. But a path does not say
whether it names the picture: in `/photo.jpg?id=5` it does not, and `?width=640`
is another file than `?width=80`. A wrong picture is worse than one fetched twice.
So the query is left out only if it is a signature of a documented kind and
nothing else (S3, Google Cloud Storage, CloudFront); see `src/key.rs`. Links that
mix a signature with other parameters, such as those of Reddit and
TikTok, count in full: the same picture is fetched again when its link changes.

**Crashes.** A picture is written under another name and renamed when all of it is
on the disk. What a crash leaves is removed at the next start.

**The cap.** 100 MB and 5,000 files. Past it the pictures not used for longest go.
The last use is the file's time of change, noted once a minute at most.

**Who can see them.** On Unix a picture has mode 0600, and the folder 0700 if it is
made here. A folder that is there keeps its rights. Pictures of an older version of
the app, which let others see them, are closed when the folder is opened.

**Damage.** Nothing is decoded here, so a file with errors inside can get through.
If the window can't show one, delete it: the server is asked again at the next `get`.

Other files in the folder are never touched. A folder belongs to one `Thumbs` (and
its clones) at a time.

All numbers are in `Limits`.
