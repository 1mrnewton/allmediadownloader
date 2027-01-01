# allmedia-core

The job list, the download queue, the settings and the events. Every UI (the
desktop app, the command line) talks to the app only through `CoreHandle`. How
it works is in the documentation of the crate: `cargo doc -p allmedia-core`.

## Repairs for sites without a release

A site changes, and its extractor no longer understands the page. With
`CoreConfig::live_fixes` the core repairs it while it runs, from two signed
files: newer values for the extractors' constants
([`allmedia-patches`](../allmedia-patches/README.md)) and extractors as scripts
([`allmedia-scripts`](../allmedia-scripts/README.md)).

**Both apps have it switched on, but nothing is fetched yet and no folder is
made:** the project has no key and no address. Once it has, they go into one
place, `BUILT_IN` in [`src/live.rs`](src/live.rs), and nothing else is to be
done ([how](../../apps/allmedia-sign/README.md)). The cache is then `live-fixes`
in the data folder, for the window and the command line alike.

- **At the start** the files in the cache count at once, without the network.
- **A look for newer ones** happens in the background every 6 to 7 hours. After
  a look that failed the pause is 5 minutes, and twice as long each time after
  that, up to those 6 to 7 hours. `Retry-After` is kept to, for up to a week.
- **When the last look was** is kept beside the cache, with what the server said.
  So a restart is no reason to look, and neither is another program with the
  same folder. If the clock is set back, the pause counts from then on.
- **Each of the two files** has looks and pauses of its own. One that is slow
  holds up nothing, and one that is not published (404 or 410) is no failure:
  what is in the cache of it stays in use.
- **A page that isn't understood** ("the site may have changed") makes the core
  look at once, if the last look is 5 minutes old and the server doesn't want to
  be left alone. As soon as one of the files is new, that link is tried again.
  The page waits 10 seconds for this at most.
- **Values and scripts change together**, for pages that are read from then on.
  One that is being read keeps what it began with.
- **The log** has a line for each file that is accepted, with its kind, number
  and how many values or scripts it has, and for each that is refused, with the
  reason. `CoreHandle::live_fixes` tells the numbers in use and the time of the
  last look.

Nothing else waits for any of this: not the start, not a download, not the
shutdown. Whatever is wrong with a file, the extractors go on with what they
have, at worst with what is built in.

## What a list shows beside the downloads

Three facts that are no part of a download but belong next to it. The code is
in [`src/row_facts`](src/row_facts), and `src/actor/row_facts.rs` looks after
it on the progress tick. A fact is told when it changes, not with every tick,
and nothing waits for the disk or a server to find one out.

- **Pictures.** `JobDetails::picture` is a file on this machine, in the folder
  `thumbnails` beside the database. What is there at the start is shown without
  a request. Others are fetched four at a time, and one that can't be had
  changes nothing about its download. `CoreHandle::picture` gets one for a link
  without a job. `CoreConfig::pictures` turns them off.
- **Free space.** `CoreHandle::conditions` has the disk of the folder for new
  downloads and of every folder a download writes to, waits for a choice in or
  found full. They are looked at every 10 seconds while somebody listens or
  something runs, and a second after a download has begun or ended. A disk is
  low when what runs needs more than is free, with 8 MiB to spare. A download
  made of parts needs room for the parts and for the file. A job that failed
  for a full disk says when there is room again (`JobDetails::has_room`) and
  doesn't start by itself.
- **No network.** Two hosts that say nothing within 90 seconds, or three if
  some refuse the connection, with no answer from anybody in between. Servers
  of one site are one host. Then nothing is started, and the jobs that failed
  for it wait (`JobDetails::waits_for_network`). The server of one that waits,
  or that would start now, gets a `HEAD` request without the user's headers,
  after 5 seconds and then ever more rarely, down to once a minute. The first
  is one that has not been tried yet. No other host is asked for this.
  Any answer sends all of them back to the queue, also one that a look at a
  link got (`CoreHandle::inspect`), but not what an extractor knows from the
  link alone. In the queue the schedule counts: outside of its times they start
  at the next one, except those the user has started by hand.
  A server that takes the connection counts as an answer, even if it resets it,
  its certificate is no good or nothing follows: then the download fails and
  says so. Behind the login page of a Wi-Fi it does the same.
  `CoreEvent::AllFinished` is not sent while one waits.
  `CoreConfig::wait_for_network` turns the waiting off, as the command line
  does: there each download just fails.

What this can't tell: two sites that are both dead look like no network while
nothing else answers, and being offline is not noticed when all downloads are
from one site. A server that takes the connection and is then silent while it is
made secure looks to a download like one that is not there, so two of them can
look like no network too. That ends with the first look, which tries a bare
connection when the time for connecting has run out.

## Cookies the user hands over

For posts that only a signed-in user can see. They come from a `cookies.txt` or
from the browser extension, one site at a time: `CoreHandle::read_cookies_file`
tells which sites are in a file, `import_cookies` keeps those of one of them,
`cookie_sites` lists what is there and `remove_cookies` forgets a site. The core
opens no browser's own store. What a cookie is, and which link it is for, is in
[`allmedia-cookies`](../allmedia-cookies).

- **They stay with their site.** For every request of a look or a download the
  jar is asked for exactly that link, and again after each redirect. The small
  pictures and the look for the network get none.
- **A `Cookie` header that came with a link** counts alone at that link's own
  server (scheme, host and port), which gets no saved ones. After a redirect to
  another server and back it gets none at all, as without saved cookies: one
  server never sees two logins in one download. A header that an extractor sends
  is joined with the saved ones, and wins where both have a cookie of the same
  name.
- **A change counts for what begins afterwards.** A download that failed with
  `FailureKind::SignInNeeded` can be resumed after an import. If it fails for
  that again, `FailureFacts::cookies_sent` says that the server that refused had
  got a saved login. What another server got does not count: a page can be fine
  and the host of its file say no.
- **One file**, `cookies.json` beside the database, which only the user can
  read. It is not encrypted. It is written whole or not at all. A damaged one,
  or one from a newer version, becomes `cookies.json.aside` with a line in the
  log, and goes with the next change: nobody can tell whose cookies are in it.
  Without a database, or with `CoreConfig::cookies` off, there is no file.
- **Values are in no answer, no error, no `Debug` text and no log.**

What it can't do: a cookie that a server sets on the way is not kept, so a login
that the site renews with every visit ends when the browser's copy moves on.

## The limits of a single torrent

`CoreHandle::set_torrent_limits` gives one torrent a download limit, an upload
limit and a seeding limit of its own. Each of the three is either `None`, as in
the settings now and when these change, or a value in the range that the setting
has. They are saved with the job, and a change counts at once while the torrent
runs.

- **The two speed limits count beside the general ones**, so the smaller of both
  is what is seen. What a torrent leaves of the general limit because of its own
  is for the other downloads. The general download limit is the one of this hour,
  if the schedule has one. What comes from web servers (web seeds) counts for the
  download limit like what comes from peers.
- **The seeding limit takes the place of the general one**, ratio and time
  together, and may be higher or lower. A torrent that sends and has reached it
  ends. One that has ended stays so when it gets a higher one, until the user
  resumes it; then it goes on as far as that. The same holds in the few seconds
  in which it says goodbye to its trackers. A limit that it has reached when it
  is resumed is switched off for this torrent.
- **`CoreHandle::torrent` tells both**: `TorrentDetails::limits` is what is set
  for this torrent alone, `None` where nothing is, and `TorrentDetails::in_force`
  what it keeps to, with the general limits. `TorrentFacts::limits` has the
  first of them for a list.

## Settings that are kept but do nothing yet

The core holds all of the user's settings (`allmedia-settings`), saves them and
tells every listener when one changes. It acts on the speed limit for downloads,
the number of downloads at once, the connections, the download folder, the
default quality, the question for the quality, the path to ffmpeg, the schedule,
the categories, the command after a download, and what is about torrents.

To one server the core opens at most 16 connections for all downloads together,
or as many as `connections` says if that is more. This follows the setting at
once; when it becomes less, as the connections that are open end.

Of those for torrents, the upload limit, the seed limits and the upload slots
count at once, also for torrents that run. With fewer slots some peers lose
theirs. The port and the search for peers without a tracker count from the first
torrent that runs, until the core stops: a change after that is for the next
start. If somebody else has the port by then, another takes its place, and
`Conditions::taken_port` names both.

These are stored, and nothing in the core acts on them:

| Setting | What is missing |
| --- | --- |
| `subtitles` | No subtitles are downloaded. |
| `watch_clipboard`, `notify`, `check_updates` | For the desktop app to act on: the core has no clipboard, no notifications and no updates. |
| `when_done`, `when_all_done` | For the desktop app to act on: the core says when a download, or everything, has finished (`CoreEvent::Finished`, `CoreEvent::AllFinished`). |
| `theme`, `reduce_motion` | Nothing: they are about the windows of the desktop app, which follows them. |
| `density`, `on_close` | For the desktop app: it has no compact rows and no tray yet. |
