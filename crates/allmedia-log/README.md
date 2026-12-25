# allmedia-log

The apps' log file, and their [crash reports](#crash-reports). The core and
the engine report through `tracing`; this crate is the subscriber that writes
those events down, one line each. Not published.

```rust
let log = allmedia_log::init(Config::new(data.join("logs").join("allmedia.log")))?;
tracing::info!(version, "app starting");
println!("{}", log.path().display());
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
- On Unix only the owner can read the file, whatever its rights were before.
  On Windows it has the rights of its folder.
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

```rust
use allmedia_log::crash::{self, About, LastRun};

// Early, on the main thread, once. The folder belongs to this app alone.
let crashes = data.join("crashes");
let about = About { name: "All Media Downloader", version: env!("CARGO_PKG_VERSION") };
let installed = crash::install(&crashes, about);

if installed.last_run() == LastRun::Killed {
    // It ended without a report: a kill, a memory fault, a power cut.
}
for mut report in crash::unseen(&crashes) {
    if report.ended_the_app() {
        println!("{}", report.text());
        println!("{}", report.issue_url("owner/name"));
    }
    report.mark_seen()?;
}

// The last thing on every way out.
installed.ended();
```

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

### What it promises

- The hook that was set before is called after ours, and a panic goes on as it
  would have: the hook does not panic, and waits for no lock of ours.
- It works without a log, and an app whose folder cannot be written to runs
  as before, without reports.
- **Whether a panic ended the app** is in the report, because the core catches
  the panic of a download and goes on. It did if it was on the thread that
  called `install`, or could not unwind, or if something panicked while the
  hooks ran. It did not if the app then said `ended()` all the same.
- **How the last run ended** is `last_run()`. A run makes a file,
  `running-…`, and `ended()` removes it. A file that is left behind was a crash
  if there is a report that says so, and a kill if not. The run keeps a lock on
  its file, so a second copy that is still going is neither. On a file system
  without locks every run counts as one that ended well.
- One run keeps at most 3 reports of panics that ended the app and 3 of
  others: the first two, and the newest in place of the one before it.
  `install` keeps the newest 10 of all runs.
- A report is about 50 KiB at most. On Unix only the owner can read it.
- `unseen` passes over what is damaged or not ours. `mark_seen` renames the
  file, from `crash-…-new.txt` to `crash-….txt`.
- `issue_url` makes a link of at most 3500 characters (2000 on Windows) and
  opens nothing. Of a long report it holds the start, and then a line that
  asks for the rest from the file. A row of more than 8 backticks is shown
  shortened. Where these numbers come from is in `src/crash/link.rs`.

### What can be in a report

The user may post it in public, so it holds less than the log:

- a link is cut to its scheme and host, or to `<link>`, which also stands for
  the `Debug` form of a `Url`, as `unwrap` and `assert_eq!` print it;
- the home folder is `~`;
- what follows the name of a `Cookie` or `Authorization` header goes, mostly
  with the rest of its line, and so does the word after `Bearer` or `Basic`;
- so do logins, e-mail addresses and queries that stand in no link.

**It can still hold**

- the names of files and folders, which often are the titles of what somebody
  downloads;
- paths outside the home folder, and on Windows the home folder's short name
  (`C:\Users\AMAOWU~1`);
- the names of sites, and the path of a link that was written without its
  scheme (`site.example/private/page`) or with its slashes encoded in another
  way than in JSON (`https:&#47;&#47;…`);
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
