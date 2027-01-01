# allmedia-store

The download list on the disk: jobs and settings in one SQLite database. Not
published.

```rust
let store = Store::open(&data_folder.join("downloads.sqlite3"))?;
store.insert_job(JobRecord::new("https://a.test/file.zip", "/downloads")).await?;
let (jobs, skipped) = store.load_jobs().await?;
store.close().await; // written, closed, and free for the next one
```

The store doesn't know the engine or the core. What they keep about a job is
JSON that it hands back as it was given (`JobRecord::resume` and `meta`), so
they can change its form without a change of the schema.

## Queues

`QueueRecord` is a queue that the user made: `load_queues`, `save_queue` and
`delete_queue`. `JobRecord::queue` says which one a job is in, and `set_queue`
moves jobs. The main queue is `QueueId::MAIN` and has no row. Whoever reads the
jobs puts those of a queue that doesn't exist into the main one; deleting a
queue does so in the same transaction, so no crash leaves half of it.

## One store per database

`Store::open` takes the operating system's lock on `<database>.lock` and fails
with `StoreError::InUse` while another store has it, in this process or
another. The lock ends with the process however the process ends. The file
stays; deleting it would let two processes lock two files of one name.

## Who can read it

Links hold logins and tokens, and saved headers hold cookies. On Unix:

- The database and all that is beside it (`-wal`, `-shm`, `-journal`, `.lock`)
  have mode 0600. The file is made so before SQLite opens it, and SQLite gives
  its own files the rights of that one.
- What an older version left open to others is closed at each open, before the
  first statement. A database that is moved aside afterwards stays closed.
- A folder that the store makes has mode 0700. One that is there keeps its
  rights, because it can be a folder of the user's, and folders above it are
  made as the system makes them.
- A disk that knows no rights (FAT, some network drives) gets a line in the
  log, and the store opens all the same.

The module `private` has what that takes, for whoever keeps something beside
the database: the core does so with its folder of torrents.

On Windows there is nothing to do: the files have the rights of their folder,
and the folders of a user's profile are closed to other users.

Nothing is encrypted. Programs that run as the same user can read all of it.

## When it can't be opened

| Error | Meaning |
|---|---|
| `InUse` | Another store has it. It is free again when that one is closed |
| `NotADatabase` | Something else has its name, or its start is damaged |
| `Damaged` | A part of it is missing or makes no sense, or it lacks our tables or columns |
| `TooNew` | A newer version of the app made it, and can still use it |
| `Io` | The folder or a file can't be made |
| `Sqlite` | Anything else that SQLite says |

The first four name the file. `StoreError::is_damaged` is true for
`NotADatabase` and `Damaged`: every open will fail until the file is moved
away. The store never does that itself, and writes nothing into such a file.

SQLite reads no more of a file than it is asked for, so `Damaged` can also
come from a call after a good open. One unreadable row is not that kind of
damage: `load_jobs` leaves it out and names it, and the others load. A file of
no bytes is an empty database, which nobody can tell from a new one.

## The schema

`src/migrations.rs` has the versions, tracked with SQLite's `user_version`.
Each runs once, in order, in a transaction. A released one is never edited.
