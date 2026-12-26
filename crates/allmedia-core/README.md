# allmedia-core

The job list, the download queue, the settings and the events. Every UI (the
desktop app, the command line) talks to the app only through `CoreHandle`. How
it works is in the documentation of the crate: `cargo doc -p allmedia-core`.

## Settings that are kept but do nothing yet

The core holds all of the user's settings (`allmedia-settings`), saves them and
tells every listener when one changes. It acts on the speed limit for downloads,
the number of downloads at once, the connections, the download folder, the
default quality, the question for the quality, the path to ffmpeg, the schedule,
the categories and the command after a download.

One of these does not count in full at once. To one server the core opens at
most 16 connections for all downloads together, or as many as `connections`
said when the core started if that is more. A number above that is reached after
the next start.

These are stored, and nothing in the core acts on them:

| Setting | What is missing |
| --- | --- |
| `subtitles` | No subtitles are downloaded. |
| `limit_upload` | Nothing is uploaded, as there are no torrents yet. |
| `watch_clipboard`, `notify`, `check_updates` | For the desktop app to act on: the core has no clipboard, no notifications and no updates. |
| `when_done`, `when_all_done` | For the desktop app to act on: the core says when a download, or everything, has finished (`CoreEvent::Finished`, `CoreEvent::AllFinished`). |
| `theme`, `density`, `reduce_motion`, `on_close` | For the desktop app: they are about its window. |
