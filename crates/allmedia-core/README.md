# allmedia-core

The job list, the download queue, the settings and the events. Every UI (the
desktop app, the command line) talks to the app only through `CoreHandle`. How
it works is in the documentation of the crate: `cargo doc -p allmedia-core`.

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
