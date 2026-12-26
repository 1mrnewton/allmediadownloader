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

## Settings that are kept but do nothing yet

The core holds all of the user's settings (`allmedia-settings`), saves them and
tells every listener when one changes. It acts on the speed limit for downloads,
the number of downloads at once, the connections, the download folder, the
default quality, the question for the quality, the path to ffmpeg, and what is
about torrents.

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
| `scheduled`, `times` | The schedule: nothing starts, stops or slows down by the clock. |
| `categories` | A finished file stays in the download folder, not in the folder of its category. |
| `when_all_done`, `then_run` | Nothing happens when the last download is done: no sleep, no quit, no command. |
| `when_done` | A finished file is not opened or shown. |
| `subtitles` | No subtitles are downloaded. |
| `watch_clipboard`, `notify`, `check_updates` | For the desktop app to act on: the core has no clipboard, no notifications and no updates. |
| `theme`, `density`, `reduce_motion`, `on_close` | For the desktop app: they are about its window. |
