# allmedia-torrent

BitTorrent, written from scratch. So far:

- **`bencode`**: the encoding every BitTorrent structure uses (BEP 3).
- **`metainfo`**: `.torrent` files, single-file and multi-file, with tracker
  tiers (BEP 12) and web seeds (BEP 19).
- **`magnet`**: magnet links (BEP 9), parsed and printed.
- **`tracker`**: HTTP trackers (BEP 3, 7, 23, 48) and UDP trackers (BEP 15,
  41), and the order in which they are asked (BEP 12).
- **`peer`**: the peer wire protocol (BEP 3) with the fast extension (BEP 6),
  the extension protocol (BEP 10) and metadata exchange (BEP 9), as messages
  and state without sockets.
- **`metadata`**: getting the info dictionary of a magnet link from peers, and
  giving it to others, whatever some of them send.
- **`pex`**: peers that tell each other of peers (BEP 11).
- **`dht`**: the distributed hash table (BEP 5), which finds peers without a
  tracker.
- **`picker`**: which block to ask which peer for.
- **`webseed`**: which bytes of which file to ask a web server for that has the
  files of a torrent (BEP 19), and what its answer is worth.
- **`storage`**: pieces on disk. Which part of which file a block belongs to,
  writing and reading blocks, checking pieces against their hashes, and
  finding out what is there already.
- **`session`**: running torrents. It joins the parts above, downloads and
  seeds.

## With and without a network

| Feature | What it adds | Dependencies |
|---|---|---|
| none | Formats and messages as plain data, and the storage | `ring`, for SHA-1 and random numbers; `icu_normalizer`, to compare file names |
| `net` (on by default) | `session::Session`, which downloads and seeds; `tracker::Announcer`, which talks to trackers; `dht::Dht`, a node on a UDP socket | `allmedia-net`, `tokio`, `tracing` |
| `webseed` (on by default) | The module `webseed`; with `net`, sessions that load from web seeds | none |

Without `net` nothing opens a socket and nothing needs an async runtime, so it
runs the same in sync code and under any runtime. `storage` reads and writes
files, with functions that block. Every other function works on bytes or text
you already hold.

```toml
allmedia-torrent = { version = "0.1", default-features = false }
```

## session

A `Session` has a port and any number of torrents. This is a whole download:

```rust
use allmedia_net::{Net, NetConfig};
use allmedia_torrent::Metainfo;
use allmedia_torrent::session::{Session, SessionConfig, TorrentRequest};
use allmedia_torrent::storage::{DiskStorage, Selection};

async fn download(torrent: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let net = Net::new(&NetConfig::default())?;
    let session = Session::start(SessionConfig::new(net)).await?;

    let metainfo = Metainfo::from_bytes(torrent)?;
    let storage = DiskStorage::open("Downloads", metainfo.info(), Selection::all())?;
    let mut request = TorrentRequest::new(metainfo, storage);
    // Give back as much as was taken, but no longer than an hour.
    request.seeding.ratio = Some(1.0);
    request.seeding.time = Some(std::time::Duration::from_secs(3_600));
    let handle = session.add(request)?;

    handle.downloaded().await?;
    let stats = handle.stats();
    println!("complete; {} bytes came, {} went", stats.downloaded, stats.uploaded);

    // Until it has given enough. `handle.stop()` would end it now.
    handle.wait().await?;
    // To be given to the next request, as `resume`.
    let _state: Vec<u8> = handle.resume_state().await?;
    session.stop().await;
    Ok(())
}
```

- **The handle.** `stats` is brought up to date four times a second and costs
  nothing to read. `pause` and `resume`, `set_files`, `set_sequential`,
  `set_seed_limit`, `set_upload_slots` and `add_peers` change a torrent while it
  runs; `peers`, `trackers`, `web_seeds` and `pieces` give its details. The
  torrent goes on without a handle, and `Session::get` gives a new one.
- **Magnet links.** `TorrentRequest::magnet` adds a torrent of which only the
  link is known; the next section is about them.
- **States.** `Checking`, then `Downloading`, then `Seeding`; `Paused`,
  `Failed` and `Stopped`. A torrent fails when its disk does. `resume` then
  looks at the files again and goes on.
- **Done** means that every chosen file is complete. It seeds from then on,
  until it is stopped or its `SeedLimit` is reached. One that `set_seed_limit`
  gives counts within a quarter of a second, with all that was sent before; if
  that is enough already, the torrent ends. `TorrentStats::enough` says which
  part of the limit it was. From then on another limit comes too late: the
  torrent ends, also while it still says goodbye to its trackers.
- **Upload slots** are how many peers are served at a time, beside one on trial.
  Another number counts at once: more peers get a slot, or some lose theirs.
- **Starting again.** With the state of the last run only files that have
  changed since are read. Without it all of them are. Either way no piece that
  is on the disk and good is downloaded again.
- **Peers** come from the trackers, the DHT, other peers (peer exchange), by
  connecting to the session, and from `add_peers`. `peers` says of each who
  named it, and `trackers` has a line for the DHT.
- **Web seeds** give pieces beside the peers, or without any. A section below
  is about them.
- **Private torrents** use their trackers and what the caller names, and
  nothing else: no DHT, no exchange. One without a tracker is refused.
- **Speed limits.** `TorrentRequest::down` and `up` take a `Throttle`: one
  function that waits until so many bytes may pass. One limiter can stand
  behind many torrents, and one throttle can ask several limiters: then the
  smallest limit is what is seen. The session asks for every step of 16 KiB at
  most, so a rate that changes behind the throttle counts from the next step on.
  What the protocol adds to the files counts as well. Web seeds go through
  `down` like the peers.
- **The end.** `stop` closes the connections, writes what has arrived, flushes
  the files and tells the trackers, for which it waits three seconds at most.
  Dropping the `Session` breaks everything off at once. In both cases no task
  is left. `Session::stop` gives what to keep: the state of each torrent, and
  the known nodes of the DHT.

### Magnet links

```rust
use allmedia_torrent::picker::Priority;
use allmedia_torrent::session::{Session, TorrentRequest};
use allmedia_torrent::storage::{DiskStorage, Selection};

async fn add(session: &Session, link: &str) -> Result<(), Box<dyn std::error::Error>> {
    let handle = session.add(TorrentRequest::magnet(link.parse()?))?;
    // Peers are asked what is in it, for as long as it takes.
    let metainfo = handle.details().await?;
    // With this file the next run need not ask again.
    std::fs::write("some.torrent", metainfo.to_bytes())?;

    // Nothing is written before this.
    let info = metainfo.info();
    let storage = DiskStorage::open("Downloads", info, Selection::all())?;
    let mut files = vec![Priority::Skip; info.files().len()];
    files[0] = Priority::Normal;
    handle.choose(storage, files).await?;
    Ok(())
}
```

- The state is `GettingDetails`, which says whether there are peers, whether
  any of them has the details, and how many per cent are here. There is no time
  limit; `stop` ends it. Then it is `WaitingForChoice`, without connections.
- `TorrentRequest::magnet_into(link, folder)` starts by itself when the details
  are here.
- The trackers and the peers in the link are used, 50 of those peers at most.
- The details count when their SHA-1 is the name in the link. Whoever sent
  something false is treated like one that sent a bad piece.
- When they are here all connections are closed, and the same peers are dialled
  again. Peers say at the start of a connection which pieces they have, and we
  do too; and only now is it known whether the torrent is private.

### The DHT

`SessionConfig::dht` is `Some` by default, with no node to join by, so it leads
nowhere until the caller names some (`dht::WELL_KNOWN_BOOTSTRAP` has those that
clients use) or a peer tells of its own. Hand over `SessionState::dht` or
`Session::dht_state()` of the last run as `DhtSettings::saved`, and the nodes to
join by are asked only if too few of the old ones answer. The node uses the UDP
port with the number of the TCP port; if somebody else has it, another one. It
speaks IPv4 only.

Each torrent that is not private searches at its start, every 15 minutes, and at
once when it has nobody to talk to. While it stays alone the pauses grow from 10
seconds to those 15 minutes, also when the DHT names peers and none of them is
there any more. Each search also makes us known.

### Web seeds

A torrent can name web servers that have its files: `url-list` in a `.torrent`
file, `ws` in a magnet link. A session loads from them over HTTP and HTTPS.
Other kinds of address are passed over.

- **What is asked for.** Whole pieces that nobody has begun, many in a row, so
  that one request brings them all: 1 MiB at first, then what the server sends
  in about eight seconds, 16 MiB at most, and always one piece at least. If
  others can give something too, it is no more than half of what is missing.
  No piece is asked from a peer and a web seed at once, except at the very end,
  when nothing else is left.
- **How many requests.** One at a time for each web seed, and four for a
  torrent. Of the web seeds that a torrent names, 32 are used.
- **Everybody gets a turn.** Whoever was asked longest ago is next, but those
  that were sent away for being slow come after the others.
- **Slow ones make room.** One that sends less than 64 KiB in a minute goes as
  soon as somebody else has nothing to do: another web seed, because the four
  places are taken or because the slow ones hold all that is left, or a
  connected peer that has the piece and serves us. What the slow one held is
  given to them, to peers first. Only the time in which we wait for the server
  counts, not that for the speed limit, for the disk or for a free connection to
  its host. A minute can turn out nearly twice as long if the server says
  nothing at its end. So:
  - `n` web seeds that send less than 16 KiB a minute keep a good one, or a
    peer, waiting for `n` times two minutes at most. It makes no difference how
    few pieces are left, how long the torrent has been there, or whether that
    web seed could not be reached for days. Once it is back, that is noticed at
    the end of its rest, within an hour.
  - That counts from when they become slow. One that begins with 64 KiB or more
    at once has a minute more for that, so with those it is `n` times four
    minutes.
  - One that sends 64 KiB a minute and more is not slow. It keeps a request for
    1 MiB for 32 minutes at most, and a longer one, or a longer piece, for so
    much longer.
  - One in between, with 16 KiB a minute and more, goes just as soon at first.
    Once it was sent away three times in a row it gets twice as long each
    further time, or it would never get a piece done. For peers only the times
    count when it had to go for one, so they wait longer only after others that
    did not get the piece done either; for a web seed only as many as it has
    failed itself. Even then each of the slow ones keeps 1 MiB for 128 minutes
    at most, and a longer piece for so much longer.
  - One that sends less than 16 KiB a minute gets no longer turns. If others
    that are of no use either have nothing to do again and again, it may never
    get a piece done.
- **Busy hosts.** The app opens a limited number of connections to each host,
  16 by default, for all it does. A web seed that has to wait for one of them
  gives its place and its pieces back as soon as somebody else has nothing to
  do. That is no fault of its own, so it does not rest. Meanwhile no other web
  seed at that host is asked. When it is asked again it is the last in the
  queue, and so web seeds at two busy hosts could take turns without either ever
  getting a connection. So between those that had to give way without having
  completed a piece since, each waits longer every time: half a second, then
  twice that, up to ten minutes. That is for one file. If a piece has parts of
  several, each of them is a request that has to wait anew, and for as long. A
  peer, or a web seed that has not had to give way since its last piece, does
  not wait for that. If one of them has a free connection again and the others
  do not, each of the others can keep it waiting for ten minutes at most, or, if
  they do get their connections in the end, for ten minutes for each file that
  the piece has a part of. Only where it takes longer than ten minutes at each
  of the hosts, every time, may nothing come from any of them.
- **Files that are not wanted** are not asked for. Only where a wanted file
  shares a piece with its neighbour, those bytes of the neighbour are needed to
  check the piece, and no others.
- **Magnet links.** A web seed cannot give the details of a torrent. It is used
  as soon as a peer has given them.
- **Private addresses.** Anybody can write a torrent, and it must not make the
  app ask things of the router or of a server at home. So a web seed on this
  machine or in a private network is refused, by its link, by the address its
  name leads to, and after every redirect. It is allowed only at the host of a
  local tracker of the same torrent: both links have to name the host in the same
  way, and that has to be a private address, such as `192.168.1.5`, or a local
  name, such as `nas.local`. A tracker at an ordinary name does not count, also
  if that name leads to a private address: then its web seed there is refused.
  The torrent decides this itself, for it names its trackers. But a tracker is
  asked anyway, so this leads to no device that the torrent could not reach
  without it. `WebSeedSettings::allow_local` allows it always, for tests.
- **Logins** in an address are sent as a header, to that server only and not
  to one it leads to. `web_seeds` shows addresses without login and query.
- **Switching them off.** `SessionConfig::web_seeds = None`.

What goes wrong has one of three ends. A web seed that is *dropped* is not
asked again until the torrent is added anew. One that *rests* is asked again
after 15 seconds, and after twice as long each further time, up to an hour. In
both cases others get what it was asked for.

| What the web seed does | What happens |
|---|---|
| It sends a bad piece | It rests, then gets one piece at a time until one is good. After the third bad piece it is dropped |
| 404, or any other refusal | Dropped |
| Its file has another size | Dropped |
| It ignores ranges and sends the whole file | Taken where the request happened to be for the whole file. The first time it was for a part, dropped, and the file is not read. So it is good for a torrent that fits into one request, and hardly for any other: a run of pieces begins and ends within files, small ones too |
| It sends the file compressed | Dropped, since nobody could say which bytes have come |
| It leads elsewhere more than five times, or to something that is not HTTP | Dropped |
| It is at a private address | Dropped without a request. If only its name leads there, it rests |
| 429, 503, any other 5xx, 408 or 425 | It rests, and for as long as `Retry-After` says if that is longer, up to an hour |
| It sends less than 64 KiB in a minute while somebody else has nothing to do | It rests. Its complete pieces are kept, and what there is of the next one is asked for anew |
| There is no free connection to its host while somebody else has nothing to do | Others are asked in its place. It does not rest |
| It cannot be reached, says nothing for 30 seconds (`NetConfig::read_timeout`, or `Timing::request` if that is less), or breaks off | It rests. What has come is kept |

### How it is built

One task owns a torrent and all that is known about it; there are no locks
around the rules. Two tasks for each peer only move bytes between its socket
and the owner, through channels that hold a few messages. Files are read and
written, and pieces hashed, on threads for blocking work.

Whatever is slow makes the others wait instead of filling the memory:

| What | Limit |
|---|---|
| Connections of a session, of a torrent, and of a torrent with one IP address | 200, 50, and 8 in each direction, counting attempts. 16 can come in where they replace those we dialled; see below |
| Connections without a whole handshake | 64, and 8 from one IP address |
| Bytes of a torrent that wait for the disk | 16 MiB, then nothing new is asked for; twice that, then nothing is read |
| Bytes of blocks between the disk and one peer | 256 KiB |
| Disk jobs of a session, and of a torrent | 8 and 4 |
| Torrents whose files are looked through at the start, at the same time | 4, beside the disk jobs |
| Addresses of peers kept for a torrent | 2 000. Of these 400 at most from the DHT, 300 that peers claim to listen at, and 200 from other peers. A tracker or the caller always gets one in ahead of those |
| Attempts to connect at the same time, for a torrent | 20, and 5 to addresses that peers claim to listen at |
| Attempts to reach an address, in a row | 10; 3 if the DHT named it, 1 if a peer did |
| Addresses from other peers that wait to be dialled | 50 |
| Addresses without anybody there that one IP address may name, as long as the torrent runs | 50, and 10 more for each at which there was somebody. Then those that wait are forgotten |
| Addresses banned by a session | 10 000, then the oldest is forgotten |
| Requests to web seeds at the same time, for a torrent | 4, and 1 to each |
| Web seeds of a torrent | 32 |
| Memory for the details of a magnet link | 32 MiB, for the largest there may be |
| Details given to a peer | four times the whole, for each connection |

The first line, the disk queue, the number of jobs and all times are in
`SessionConfig`.

### Peers that misbehave

- A piece counts only when its hash is right. The peer that is found to have
  sent a bad one, and any that breaks the protocol, is cut off. The address
  where it was found is banned as long as the session runs: it is not dialled
  for any torrent, whoever names it, and a peer that connects and says that it
  listens there is sent away. If it had connected to us, its name is banned on
  that IP address, before or after.
- The same IP address with another port is not banned. A household, a school or
  all customers of a mobile network can share one address, and each client there
  has its own port. But after three such peers from one IP address nobody is let
  in from there for 5 seconds, and twice as long each further time, up to an
  hour.
- A peer that connects to us can say that it listens at any port. That counts
  only until a tracker, the caller, the DHT or another peer names the same
  address: then the address is dialled like a new one, whatever the peer that
  claimed it is or did.
- Requests that are not answered within a minute go to other peers. Three such
  minutes in a row, and the connection is closed. Meanwhile such a peer
  gets nothing from us, except on trial.
- An address that leads nowhere is dialled again after 15 seconds, then 30,
  60 and so on, and forgotten after ten times.
- Made-up addresses from the DHT and from other peers cost a few attempts and a
  share of the list; see the table. Whoever names many at which nobody is
  stops being heard.
- A peer that was of no use for 20 seconds makes room if others wait, for a
  place in the torrent or for one of the eight at its IP address.
- Two peers that dial each other at the same moment keep the connection that the
  one with the greater id has opened, also when there is no place left in the
  torrent or at the IP address. Of those that others have opened, one IP address
  can come to 16 in that way, instead of 8.
- Whoever asks for a torrent that is not there, or that is paused, gets no
  answer.

Not done yet: only TCP is spoken, connections are not encrypted, and no router
is asked to open the port.

### Checked with other programs

| When | What | From whom |
|---|---|---|
| 30 December 2026 | Armbian 26.11.3 for the Raspberry Pi 4, 235 MB, by a magnet link without web seeds: details after 3 seconds, all of it after 38, and the SHA-256 is the project's | Transmission 4.0.6 and 4.1.5, qBittorrent 5.3.1. The DHT named two of them (75 % of the bytes), a tracker the third |

They only gave: all three had the whole file, so nothing was sent to another
program, and none of them was found by peer exchange. The check is
`tests/torrent_live.rs` in `allmedia-core`, and it is run by hand. Between
copies of this app both directions are tested, in `tests/torrent_swap.rs` there.

## bencode

`decode` gives a `Value` that borrows from the input (byte strings are slices
of it, nothing is copied) and remembers the exact bytes each value was read
from. `Item` is the owned counterpart for building data; it always encodes
canonically, with dictionary keys sorted.

```rust
use allmedia_torrent::bencode::{self, Item};

fn main() -> Result<(), bencode::Error> {
    let value = bencode::decode(b"d3:cow3:moo4:spaml1:a1:bee")?;
    assert_eq!(value.get("cow").and_then(|v| v.as_str()), Some("moo"));
    let spam = value.get("spam").and_then(|v| v.as_list()).unwrap_or_default();
    assert_eq!(spam.len(), 2);
    // The bytes a value was decoded from, untouched.
    assert_eq!(value.get("spam").map(|v| v.raw()), Some(&b"l1:a1:be"[..]));

    let item = Item::dict([
        ("spam", Item::list([Item::from("a"), Item::from("b")])),
        ("cow", Item::from("moo")),
    ]);
    assert_eq!(item.encode(), b"d3:cow3:moo4:spaml1:a1:bee");
    Ok(())
}
```

`decode_prefix` reads one value and hands back the bytes after it, for
messages that carry a bencoded header followed by raw data.

## metainfo

```rust
use allmedia_torrent::bencode::Item;
use allmedia_torrent::metainfo::{Error, Metainfo};

fn main() -> Result<(), Error> {
    // Normally the bytes of a .torrent file. Here one is built on the spot:
    // two files, 40 000 bytes, in pieces of 16 384 bytes.
    let file = |length: i64, path: &[&str]| {
        Item::dict([
            ("length", Item::from(length)),
            ("path", Item::list(path.iter().map(|part| Item::from(*part)))),
        ])
    };
    let info = Item::dict([
        ("name", Item::from("album")),
        ("piece length", Item::from(16_384)),
        ("pieces", Item::from(vec![0; 3 * 20])),
        ("files", Item::list([file(30_000, &["one.flac"]), file(10_000, &["art", "cover.jpg"])])),
    ]);
    let bytes = Item::dict([
        ("announce", Item::from("http://tracker.example/announce")),
        ("info", info),
    ])
    .encode();

    let torrent = Metainfo::from_bytes(&bytes)?;
    let info = torrent.info();
    println!("{} names {}", torrent.info_hash(), info.name());
    assert_eq!(info.total_length(), 40_000);
    assert_eq!(info.piece_count(), 3);
    assert_eq!(info.files()[1].offset(), 30_000);
    assert_eq!(torrent.tracker_tiers(), [["http://tracker.example/announce"]]);

    // Where a file belongs on disk, relative to the download folder.
    let path = info.safe_path(1).unwrap_or_default();
    assert!(path.ends_with("album/art/cover.jpg"));

    // The same torrent as a magnet link.
    println!("{}", torrent.magnet());
    Ok(())
}
```

`Info::from_bytes` reads an `info` dictionary on its own, which is how a
download that starts from a magnet link receives it from peers.

## magnet

```rust
use allmedia_torrent::magnet::{Error, Magnet};

fn main() -> Result<(), Error> {
    let magnet: Magnet = "magnet:?xt=urn:btih:a9993e364706816aba3e25717850c26c9cd0d89d\
        &dn=Some+file.iso&xl=1048576\
        &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce\
        &ws=https%3A%2F%2Fmirror.example%2Fsome%20file.iso"
        .parse()?;
    assert_eq!(magnet.info_hash().to_string(), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(magnet.name(), Some("Some file.iso"));
    assert_eq!(magnet.length(), Some(1_048_576));
    assert_eq!(magnet.trackers(), ["udp://tracker.example:6969/announce"]);
    assert_eq!(magnet.web_seeds(), ["https://mirror.example/some file.iso"]);

    // Printing gives a link that parses to the same value.
    let again: Magnet = magnet.to_string().parse()?;
    assert_eq!(again, magnet);

    // The older base32 form names the same torrent.
    let base32: Magnet = "magnet:?xt=urn:btih:VGMT4NSHA2AWVOR6EVYXQUGCNSONBWE5".parse()?;
    assert_eq!(base32.info_hash(), magnet.info_hash());
    Ok(())
}
```

## tracker

`Announcer` keeps the trackers of one torrent informed and gets peers from
them.

```rust
use std::time::Duration;

use allmedia_net::{Net, NetConfig};
use allmedia_torrent::tracker::{Announcer, Progress, Tiers};
use allmedia_torrent::{Metainfo, PeerId};

async fn peers(torrent: &Metainfo) -> Result<(), Box<dyn std::error::Error>> {
    let net = Net::new(&NetConfig::default())?;
    let tiers = Tiers::shuffled(torrent.tracker_tiers());
    let mut announcer = Announcer::new(net, torrent.info_hash(), PeerId::random()?, 6881, tiers)?;

    let mut progress = Progress { left: torrent.info().total_length(), ..Progress::default() };
    let limit = Duration::from_secs(120);
    let announced = announcer.announce(progress, limit).await?;
    for peer in &announced.reply.peers {
        println!("{}", peer.address);
    }

    // Again when the tracker wants to hear from us,
    tokio::time::sleep(announcer.due_in()).await;
    announcer.announce(progress, limit).await?;
    // at once when the download is complete,
    progress.left = 0;
    announcer.announce(progress, limit).await?;
    // and when we leave.
    announcer.stop(progress, Duration::from_secs(5)).await?;
    Ok(())
}
```

- **Order.** Tiers are asked one after another. Within a tier the order is
  shuffled once, and a tracker that answers moves to the front.
- **More peers.** `announce_more` asks the next tier beside the one that has
  answered. There a tracker is asked again only after the `min interval` it has
  named, or after its whole interval if it has named none. A session does so
  ten seconds after the last announce while it needs peers, and never for a
  private torrent, which uses one tracker at a time (BEP 27).
- **Failures.** Trackers that fail are asked again after 30 seconds, and after
  twice as long each time, up to half an hour. That another tier has answered
  `announce_more` and rests does not put this off.
- **Events.** `started`, `completed` and `stopped` are added where they
  belong, for each tracker on its own. `stopped` goes only to trackers that
  answered. A torrent that was complete from the start never sends
  `completed`.
- **Intervals.** `due_in` says when the next announce is due and `allowed_in`
  when one just for more peers is allowed. One that comes too early is not
  sent and gives `Error::TooSoon`; `completed` and `stopped` may go at any
  time. After a round without an answer `due_in` is 30 seconds, and twice as
  long each further time, up to half an hour.
- **Time.** The caller's limit holds for the whole round and is shared among
  the trackers that are left to ask: none gets more than half of what is
  left while another one waits, nor more than 45 seconds. Trackers there was
  no time for are named in the error as not asked.
- **UDP.** Lost packets are sent again after 15, 30, 60 ... seconds
  (BEP 15), and a connection id is used again for a minute.
- **HTTP.** Requests go through `allmedia-net`, with its proxy and connection
  limits but without its retries: the next tracker is the retry.

`scrape` asks for the counts of torrents without joining them.

The parts are usable alone, without `net`: `tracker::http` builds links and
reads replies, `tracker::udp` writes and reads packets, for a client and for a
tracker.

### Passkeys

A private tracker knows its members by a key in the path or the query of its
link. Errors, `Debug` output and log lines therefore name a tracker by scheme
and host only (`TrackerName`), and what a tracker's own message repeats of
its link is replaced by `***`: every part of four characters or more, in any
letter case and with or without percent signs, except for plain words such as
`announce` and `passkey`. The links themselves come only from
`Tiers::iter` and the functions that build a link.

### Limits

| What | Limit |
|---|---|
| Length of an HTTP reply, unpacked | 1 MiB |
| Peers kept from one reply | 1 000, each address once |
| Interval and least interval | 1 minute to 6 hours; 30 minutes if none is given |
| A tracker's message | 300 characters |
| Torrents in one scrape | 74 |

Peers with port 0, or with an address nothing can connect to (unspecified,
multicast, broadcast), are dropped. So are peers given by host name instead of
address. A compact list that is not a whole number of entries is an error. UDP
packets from another address, or with another transaction id, are ignored and
the wait goes on.

Not done yet: a tracker that has an IPv4 and an IPv6 address is asked over
IPv4 only, unless there is no way to it.

## storage

`DiskStorage` keeps the pieces of a torrent in its files. `MemoryStorage` does
the same in memory, for tests and small torrents; both are a `Storage`.
`Layout` is the arithmetic behind them, without I/O.

```rust
use std::sync::atomic::AtomicBool;

use allmedia_torrent::Metainfo;
use allmedia_torrent::peer::Block;
use allmedia_torrent::storage::{DiskStorage, Error, Selection, Storage};

fn download(
    torrent: &Metainfo,
    saved: &[u8],
    blocks: impl Iterator<Item = (Block, Vec<u8>)>,
) -> Result<Vec<u8>, Error> {
    // Only the first file and the third.
    let storage = DiskStorage::open("Downloads", torrent.info(), Selection::only([0, 2]))?;

    // What is there from last time. Files that did not change since the state
    // was saved are not read again.
    let cancel = AtomicBool::new(false);
    storage.resume(
        saved,
        &mut |progress| println!("{} of {}", progress.done, progress.total),
        &cancel,
    )?;

    for (block, data) in blocks {
        match storage.write_block(block, &data) {
            // The last blocks are often asked of several peers.
            Ok(()) | Err(Error::AlreadyVerified(_)) => {}
            Err(error) => return Err(error),
        }
        // Once the last block of a piece is written:
        if storage.verify(block.index)? {
            println!("piece {} is good", block.index);
        }
    }
    storage.save_state()
}
```

- **It blocks.** Under an async runtime, call it on a thread that may block,
  such as one of `tokio::task::spawn_blocking`. Several threads may use one
  storage at once.
- **Files** are made when their first byte is written, with their folders, and
  have their final name from then on: there is no ending such as `.part` that
  marks an incomplete one. A file without bytes is made with the block beside
  it, or by `create_empty_files`.
- **Pieces** count only after `verify` or a check found their hash right, and
  only those are read for others. They are not written again.
- **Selection.** Files that are not selected do not appear. Where they share a
  piece with one that is, their bytes go to `.<name>.parts` in the download
  folder, or to `.<info-hash>.parts` if another torrent of that name has that
  one, and move to the real file if it is selected later. The selection can
  change at any time.
- **Finding what is there.** `check` reads everything and changes nothing.
  `save_state` gives bytes to keep, and `resume` takes them and reads only the
  files whose size or time of change is not the same any more, and what was not
  checked yet when the state was saved.
- **Errors** tell a full disk (`DiskFull`), a missing permission
  (`NoPermission`) and a missing file (`Missing`) apart, each with the path.
- **Limits.** At most 64 files are open at once. Pieces longer than 4 GiB are
  refused: peers could not name the places in them.

A file that is at such a path already is taken for an earlier download and
written over where it is wrong. Picking a folder where that harms nobody is up
to the caller. One that knows whose the files are says so with
`DiskStorage::open_among`: then only the torrent's own are written to, and any
other is `InTheWay`. It is told of each file that the storage makes, and when
all pieces of one of those are there.

## Input from strangers

Torrent files and magnet links come from anyone, so everything here expects
the worst of its input.

- **No panics.** Every failure is an error value. The tests feed 23 000
  random and damaged inputs through the decoder and the torrent reader, and
  150 000 damaged replies and packets through the readers of `tracker`.
- **Nesting is bounded.** Lists and dictionaries may sit 100 deep
  (`bencode::MAX_DEPTH`); a `.torrent` file needs five levels. A megabyte of
  `l` is refused after 101 bytes.
- **No length is trusted.** A string length is compared with the bytes left
  before it is used; integers are `i64` and overflow is an error; file
  lengths are added with an overflow check. Memory use follows the size of
  the input, never a number inside it.
- **Paths cannot leave the download folder.** See below.

### What is accepted, and what is not

| Input | Treatment |
|---|---|
| Integers with leading zeros, `-0`, no digits | Rejected |
| A string longer than the data left, bytes after the top value | Rejected |
| Dictionary keys out of order | Accepted; the bytes are kept as they are, because such files exist and their info-hash is that of those bytes. `Dict::is_sorted` tells |
| The same dictionary key twice | Rejected: two readers could pick different values |
| Names that are not UTF-8 | The `name.utf-8` / `path.utf-8` variant is used when present. Otherwise the name is shown with U+FFFD for every byte that is not UTF-8 and written to disk with those bytes as `%XX`, so names that differ stay different files. The hashes do not depend on names, so the torrent still downloads |
| A `\` in a name that is not UTF-8 | Accepted as half of a character (0x5C is the second byte of many characters in Shift-JIS, GBK and Big5); written to disk as `%5C`. In a name that is UTF-8 it is a separator and the torrent is refused |
| Padding files (BEP 47) | Accepted, also several on one path and without a path. They are not written to disk: `Info::safe_path` gives `None` for them |
| Piece length of zero or less, `pieces` not a multiple of 20 bytes, a piece count that does not match the lengths, a negative length, no files, both `length` and `files` | Rejected |
| Malformed keys around `info` (trackers, web seeds, comment, dates) | Skipped; they are hints |
| A version 2 torrent or magnet link without a version 1 hash | `Unsupported`. A hybrid is read as version 1 |
| Unknown magnet parameters | Kept, in order, and printed again |

### The info-hash

It is the SHA-1 of the `info` dictionary as its bytes stood in the file, never
of a re-encoding. A file with unsorted keys, or with keys this crate does not
know, gets the same hash every other client gives it.

### File paths

A torrent is refused if its name or any part of a file's path is empty, is
`.` or `..`, contains `/` or `\`, is a drive such as `C:`, or contains a NUL
byte; an absolute path is refused in every form it can take.

What remains goes through `Info::safe_path`, the only path that should reach
the disk. It replaces what some file systems cannot hold (`< > : " | ? *`,
control characters, dots and spaces at the end of a name) with `_` and puts a
`_` before names Windows keeps for devices (`CON`, `NUL`, `COM1` ...). The
rules are the same on every system, so a torrent lands on the same paths
everywhere. Two files that would land on one path, or a file standing where
another needs a folder, make the torrent invalid.

Invisible characters that set the direction of writing are dropped. With one
of them, a program called `photo<U+202E>gpj.exe` looks like `photoexe.jpg` in a
list of files. The names that the crate gives for showing still have them.

A name that is not UTF-8 keeps every byte on its way to the disk: what is
plain stays, and the rest (the bytes that are not UTF-8, `%`, and all that
would become a `_` above) is written as `%XX`. `Песня.mp3` and `Слово.mp3` in Windows-1251
both show as `�����.mp3`, and are `%CF%E5%F1%ED%FF.mp3` and
`%D1%EB%EE%E2%EE.mp3` on disk.

Padding files (BEP 47) are zeros between files that exist in the pieces only.
`safe_path` has no path for them, so they are never created. Their own
paths cannot conflict with anything (BEP 47 recommends `.pad/<length>`, the
same for every padding file of one length) and may be missing.

`DiskStorage` adds what depends on the disk:

- Two files whose paths differ only in letter case or in how Unicode spells
  them (`é` as one character or as two) are one file on macOS and Windows, so
  such a torrent is refused, on every system alike. So is one with a file `a`
  and a folder `A`.
- Every part of a path is looked at before a file is opened. A symbolic link
  is not followed, wherever it leads; only the download folder itself may be
  one. A file where a folder must be, or anything but a file where a file must
  be, is an error.
- A name that is too long for the file system is an error when the file is
  opened.

Between the look and the opening there is a moment in which another program
could swap a folder for a link. That is not prevented; such a program can
write to those places itself.

## Examples

`torrent-info` prints what a `.torrent` file or a magnet link says:

```text
cargo run -p allmedia-torrent --example torrent-info -- some.torrent
cargo run -p allmedia-torrent --example torrent-info -- "magnet:?xt=urn:btih:..."
```

`tracker-announce` announces it to its trackers, prints the peers they give,
and leaves again:

```text
cargo run -p allmedia-torrent --example tracker-announce -- some.torrent
```

`torrent-get` downloads it into a folder. A second start goes on where the
first one ended, and with `--seed` it gives to others until Return is pressed.
`--file <number>` chooses one of its files, and `--no-dht` does without the DHT:

```text
cargo run --release -p allmedia-torrent --example torrent-get -- some.torrent Downloads
cargo run --release -p allmedia-torrent --example torrent-get -- "magnet:?xt=urn:btih:..." Downloads
```

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
