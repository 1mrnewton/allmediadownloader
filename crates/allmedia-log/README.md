# allmedia-log

The apps' log file, and their [crash reports](#crash-reports). The core and
the engine report through `tracing`; this crate is the subscriber that writes
those events down, one line each. Not published.

```rust,no_run
# use std::{error::Error, path::Path};
# fn start(data: &Path) -> Result<(), Box<dyn Error>> {
use allmedia_log::Config;

let log = allmedia_log::init(Config::new(data.join("logs").join("allmedia.log")))?;
tracing::info!(version = "1.0", "app starting");
println!("{}", log.path().display());
# Ok(())
# }
```

```text
2026-12-25T09:55:19.123Z INFO  allmedia_core::actor core loaded jobs=4
2026-12-25T09:55:21.480Z WARN  allmedia_core::actor::progress couldn't save progress: disk full
```

A line is the UTC time, the level, the target, the message, then the event's
fields. A value with a space in it is quoted, and a line longer than 8 KiB is
cut.

Much of what is logged comes from servers: file names, error texts. None of it
can break out of its line. Line breaks, control characters (a terminal's
escape codes among them) and marks that turn the direction of the text are
written out, as `\n` or `\u{1b}`.

## Settings (`Config`)

| Field | Default | Meaning |
|---|---|---|
| `file` | | The log file. Missing folders above it are made |
| `level` | `INFO` | The lowest level written. `ALLMEDIA_LOG=error\|warn\|info\|debug` overrides it |
| `max_size` | 1 MiB | At this size the file becomes `<name>.1`, replacing an older one, and a new file starts |
| `stderr` | `false` | Also copy every line to stderr |

`level` is for our own crates (targets that start with `allmedia`). Other
crates are heard from `WARN` up only: at `DEBUG` an HTTP library would fill
the file with its frames.

## What it promises

- `init` installs the log for the whole process, once. A second call is an
  error, and so is a file that cannot be made; neither panics, and after
  either nothing is installed.
- Logging never fails for the caller. A line that cannot be written is
  dropped, and the next one tries to open the file again. A line that a full
  disk cut short is ended before the next one is written; an app that starts
  while the disk is still full has its log once there is room.
- Each line is one write to the file, made before the call returns, so the
  last lines before a crash are there. Nothing needs flushing on the way out.
- A log that was deleted while the app runs is made again at the next line.
- At the cap the newest lines stay: all of the full file as `<name>.1`, or its
  newer half where it cannot be renamed.
- Two processes may write to one file. Neither cuts into the other's lines,
  and each follows when the other moves the file aside.
- On Unix only the owner can read the file and the older one beside it,
  whatever their rights were before. A folder that is made for them is open to
  the owner only; one that is there keeps its rights. On Windows all of them
  have the rights of the folder they are in.
- Spans are accepted and not written.

## No secrets

The crate writes what it is given. **Keep the queries of links, cookies,
headers and passwords out of events**: a query often holds a signature or a
token, and people attach logs to bug reports.

Links have a safety net, because one is easily logged whole: in anything of
the form `scheme://…` the user name, the password, the query and the fragment
are left out, also of a link inside another one's path. If what stands for the
host cannot be one (a password with a `/` in it does that), nothing of the
link stays. Of a link that is only a query, like `magnet:?…`, the scheme stays.
The slashes may be written as in JSON, `\/` or `\u002F`.
In the `Debug` form of a `Url` each part of the link has a field of its own, and
the password is one of them: `…` stands for all of it. The net knows nothing
about other secrets, nor about a link written without its scheme.

A space, `"`, `<` or `>` ends a link, so what follows one of them in a password
or a query stays in the line. In a link that was parsed they are encoded: log
the parsed one, with `Display`.

For a text that is meant to be one link and may be broken, there is
`bare_link`. It keeps a host and a path where it can tell them from a login,
and writes `…` where it cannot: `//user:password@host/v` becomes `//host/v`,
and `ftp:/user:password@host/v` becomes `…`.

## Crash reports

`crash::install` writes a report of every panic into a folder on this
computer. Nothing is sent. The next start finds the reports and can offer to
open a GitHub issue with one filled in, for the user to read and post.

```rust,no_run
# use std::path::Path;
use allmedia_log::crash::{self, About, LastRun};

# fn start(data: &Path) {
// Early, on the main thread, once. The folder belongs to this app alone.
let crashes = data.join("crashes");
let about = About { name: "All Media Downloader", version: env!("CARGO_PKG_VERSION") };
let installed = crash::install(&crashes, about);

if installed.last_run() == LastRun::Killed {
    // It ended without a report: a kill, a memory fault, a power cut.
}

// The last thing on every way out.
installed.ended();
# }
```

A report looks like this:

```text
All Media Downloader 0.1.0 crash report

Time: 2026-12-25T19:36:35.473Z
System: macos aarch64
Ended the app: yes
Thread: main
Place: apps/allmedia-desktop/src/view/list.rs:108:13
Message: index out of bounds: the len is 3 but the index is 3

Backtrace, counted from allmedia_log::crash::on_panic:
11: +0x5ed50 core::panicking::panic_fmt
...

The last lines of the log:
2026-12-25T19:36:35.473Z INFO  allmedia_core::actor core loaded jobs=4
...
```

### Showing them

A dialog shows one report after another, each once, with `text` in a box and
`issue_url` behind a button:

```rust,no_run
use std::path::Path;

use allmedia_log::crash::{self, Report};

/// The reports of crashes nobody has seen, the oldest first. The dialog takes
/// the next one when it is done with the one before, and closes at `None`.
fn to_show(crashes: &Path) -> impl Iterator<Item = Report> + use<> {
    let unseen = crash::unseen(crashes).into_iter();
    // The others are about downloads that failed while the app went on.
    let of_crashes = unseen.filter(Report::ended_the_app);
    of_crashes.map(|mut report| {
        // Now, and not when the dialog closes: should the app crash while it
        // shows a report, the next start must not try the same again.
        let _ = report.mark_seen();
        report
    })
}

fn show(crashes: &Path) {
    for report in to_show(crashes) {
        println!("{}", report.text());
        // For the browser, if the user asks for it. "owner/name" will do, too.
        println!("{}", report.issue_url(env!("CARGO_PKG_REPOSITORY")));
        println!("{}", report.path().display());
    }
}
```

Call `unseen` after `install`, which removes old reports. The text has at most
50 KiB, with `\n` for line breaks and no other control characters. A report
that was marked keeps its file, so `path` still leads there.

### What it promises

- The hook that was set before is called after ours, and a panic goes on as it
  would have: the hook does not panic, and waits for no lock of ours.
- It works without a log, and an app whose folder cannot be written to runs
  as before, without reports.
- **Whether a panic ended the app** is in the report, because the core catches
  the panic of a download and goes on. It did if it was on the thread that
  called `install`, or could not unwind, or if something panicked while the
  hooks ran. It did not if the app then said `ended()` all the same. One case
  is told wrong: a panic in a callback of the system on another thread, if the
  callback itself has a value to drop. Rust ends the process there without
  another word, so the report says that the app went on, and `last_run()` that
  it was killed.
- **How the last run ended** is `last_run()`. A run makes a file,
  `running-…`, and `ended()` removes it. A file that is left behind was a crash
  if there is a report that says so, and a kill if not. The run keeps a lock on
  its file, so a second copy that is still going is neither. On a file system
  without locks every run counts as one that ended well.
- One run keeps at most 3 reports of panics that ended the app and 3 of
  others: the first two, and the newest in place of the one before it.
  `install` keeps the newest 10 of all runs, and every one of a run that has
  just crashed: those go at the start after that. Files that cannot be read do
  not count among the 10.
- A panic that ends the app keeps its reason, also while other threads panic.
  Whether theirs would have been caught is not known any more, so each report
  that was being written at that moment stays, too, and says that its panic
  ended the app. With 8 threads that panicked without a pause, the reason was
  there after all of 240 crashes, among up to 9 reports that say so. With 16
  the folder had up to 19 files, and the reason was still there after the next
  start, in all of 10 runs.
- One reason can be the wrong one. `resume_unwind` passes a panic on without
  calling a hook. If that panic then reaches a callback of the system, on a
  thread that had caught another panic before, the report has the message, the
  time and the backtrace of the older one. The panic that was passed on has a
  report as well, from where it started, and that one says that the app went on.
- On a full disk there are no reports, and no empty files either. If there was
  room for its start, a report without its end is shown as it is.
- A report is about 50 KiB at most. On Unix only the owner can read it, and
  the folder, if it is made here, is open to nobody else.
- `unseen` passes over what is damaged or not ours. `mark_seen` renames the
  file, from `crash-…-new.txt` to `crash-….txt`.
- `issue_url` makes a link of at most 3500 characters (2000 on Windows),
  whatever is in the report, and opens nothing. Most reports are too long for
  that. Then the middle of the backtrace is left out, and older lines of the
  log if they need more than their share: `(lines left out here: 87)` stands
  in their place. What still does not fit, a long message or an endless line,
  ends with `…`, and so does a row of more than 8 backticks. A line below the
  report asks for the file, by its name. Where the numbers come from is in
  `src/crash/link.rs`. `issue_url_as_shown` does the same with a text that the
  app has changed to show it.

### What can be in a report

The user may post it in public, so it holds less than the log:

- a link is cut to its scheme and host, or to `<link>`, which also stands for
  the `Debug` form of a `Url`, as `unwrap` and `assert_eq!` print it;
- the home folder is `~`;
- what follows the name of a `Cookie` or `Authorization` header goes, unless it
  is a plain sentence: `the cookie file is damaged` stays. A `:`, `;`, `=` or
  `>`, a quote, a bracket, a tab or a line break anywhere behind the name makes
  it more than that. If a value stands right behind the name and ends on its
  line, as in `cookie: Some("a=b"),`, that line goes, with those below it that
  are indented deeper. Otherwise all of the message goes from there, as with
  `bad cookie Some(` and the value below. So a message about cookies may lose
  its end; the place of the panic and the backtrace stay;
- so does the word after `Bearer` or `Basic`;
- so do logins, e-mail addresses and queries that stand in no link.

**It can still hold**

- the names of files and folders, which often are the titles of what somebody
  downloads;
- paths outside the home folder, and on Windows the home folder's short name
  (`C:\Users\AMAOWU~1`);
- the names of sites, and the path of a link that was written without its
  scheme (`site.example/private/page`) or with its slashes encoded in another
  way than in JSON (`https:&#47;&#47;…`);
- the value of a cookie that is printed before the header's name and not after
  it, as a word of a plain sentence (`bad cookie abc123`), or on a line of its
  own below one that has something else right behind the name
  (`cookie: refused`, and `abc123` below that);
- any other secret, such as what follows `password=`. Keep those out of panic
  messages, as out of the log.

The app shows the whole report before anything is posted.

### Reading a backtrace

A release build is stripped: its frames have no name, or a wrong one
(`__mh_execute_header`). The numbers are what counts. They are the distance
from the function `allmedia_log::crash::on_panic`, the same on every computer
for one build, and a copy of that build with its symbols turns them into
functions and lines. On macOS, for frame `12: +0x3f1d4` and an app that was
built with `debug = "line-tables-only"` and `split-debuginfo = "packed"`:

```sh
nm allmedia.dSYM/Contents/Resources/DWARF/allmedia | grep on_panic   # 0000000100009690
# 0x100009690 + 0x3f1d4 - 1: a frame has the address after its call.
atos -i -o allmedia.dSYM/Contents/Resources/DWARF/allmedia -arch arm64 -l 0x100000000 0x100048863
```

The release profile keeps no such copy yet. Without it a report from a release
still has the place and the message of the panic.
