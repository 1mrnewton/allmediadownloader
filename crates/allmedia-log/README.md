# allmedia-log

The apps' log file. The core and the engine report through `tracing`; this
crate is the subscriber that writes those events down, one line each. Not
published.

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
The net knows nothing about other secrets, nor about a link written without
its scheme.

A space, `"`, `<` or `>` ends a link, so what follows one of them in a password
or a query stays in the line. In a link that was parsed they are encoded: log
the parsed one, with `Display`. The `Debug` form of a `Url` has the password in
a field of its own, where the net does not see it.

For a text that is meant to be one link and may be broken, there is
`bare_link`. It keeps a host and a path where it can tell them from a login,
and writes `…` where it cannot: `//user:password@host/v` becomes `//host/v`,
and `ftp:/user:password@host/v` becomes `…`.
