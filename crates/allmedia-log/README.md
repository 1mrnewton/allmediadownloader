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
fields. A value with a space in it is quoted, a line break is written as `\n`,
and a line longer than 8 KiB is cut.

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
  dropped, and the next one tries to open the file again.
- Each line is one write to the file, made before the call returns, so the
  last lines before a crash are there. Nothing needs flushing on the way out.
- Spans are accepted and not written.

## No secrets

The crate writes what it is given. **Keep the queries of links, cookies,
headers and passwords out of events**: a query often holds a signature or a
token, and people attach logs to bug reports.

Links have a safety net, because one is easily logged whole: in anything of
the form `scheme://…` the user name, the password, the query and the fragment
are left out. It knows nothing about other secrets, nor about a link written
without its scheme.
