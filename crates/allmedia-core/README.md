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

**No app gives any yet, so nothing is fetched and no folder is made.** The
project has no key and no address. Once it has, they go into one place,
`BUILT_IN` in [`src/live.rs`](src/live.rs), and each app sets
`config.live_fixes = LiveFixes::built_in(&data_folder)`. The cache is then
`live-fixes` in the data folder, for the window and the command line alike.

- **At the start** the files in the cache count at once, without the network.
- **A look for newer ones** follows in the background, and another every 6 to 7
  hours. After a look that failed the pause is 5 minutes, and twice as long each
  time after that, up to those 6 to 7 hours. `Retry-After` is kept to, for up to
  a week.
- **A page that isn't understood** ("the site may have changed") makes the core
  look at once, if the last look is 5 minutes old. If there is something new,
  that link is tried once more. The page waits 10 seconds for this at most.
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

## Settings that are kept but do nothing yet

The core holds all of the user's settings (`allmedia-settings`), saves them and
tells every listener when one changes. It acts on the speed limit for downloads,
the number of downloads at once, the connections, the download folder, the
default quality, the question for the quality, the path to ffmpeg, the schedule,
the categories, the command after a download, and what is about torrents.

One of these does not count in full at once. To one server the core opens at
most 16 connections for all downloads together, or as many as `connections`
said when the core started if that is more. A number above that is reached after
the next start.

Of those for torrents, the upload limit and the seed limits count at once, but
for a torrent that has seed limits of its own. The upload slots count for a
torrent that starts after the change. The port and the search for peers without
a tracker count from the first torrent that runs, until the core stops: a change
after that is for the next start.

These are stored, and nothing in the core acts on them:

| Setting | What is missing |
| --- | --- |
| `subtitles` | No subtitles are downloaded. |
| `watch_clipboard`, `notify`, `check_updates` | For the desktop app to act on: the core has no clipboard, no notifications and no updates. |
| `when_done`, `when_all_done` | For the desktop app to act on: the core says when a download, or everything, has finished (`CoreEvent::Finished`, `CoreEvent::AllFinished`). |
| `theme`, `reduce_motion` | Nothing: they are about the windows of the desktop app, which follows them. |
| `density`, `on_close` | For the desktop app: it has no compact rows and no tray yet. |
