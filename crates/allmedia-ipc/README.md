# allmedia-ipc

One running instance of the app, and what others hand to it: links, and the
cookies of one site from the browser extension. A second launch, and
the browser's native host, reach the app that is already running over a local
socket: a Unix socket, or a named pipe on Windows. Not published.

```rust
match claim(&Endpoint::new(&data_folder)?).await? {
    // This process is the app, until the listener is closed or dropped.
    Claim::Primary(mut listener) => {
        while let Some(event) = listener.next().await {
            if let Event::Request { request, answer } = event {
                // Show the window, add the links, then:
                answer.accept(); // or answer.refuse("the disk is full")
            }
        }
    }
    // Another one is. Give it the links and leave.
    Claim::Secondary(app) => {
        app.send(&Request::add(links), Duration::from_secs(10)).await?;
    }
}
```

`claim` needs a tokio runtime with I/O and time, which then serves the
clients. `Listener::next` can be awaited anywhere. A process that never is the
app itself uses `Client::new(&endpoint)` and gets `Error::NotRunning` when
there is none.

## Who is the app

The one that holds the operating system's lock on `<data folder>/ipc/lock`.
The lock ends with the process however the process ends, so after a crash the
next start is the app at once, although the old socket is still there. Only
the holder of the lock removes a socket. The lock file is never deleted.

- Two data folders are two apps. One folder is one app, however its path is
  written.
- A process that finds the lock taken and nobody listening waits: the other
  one is just starting, or just quitting. After 5 seconds it gives up with
  `Error::Unresponsive`; it never takes the place of an app that hangs.
- `Listener::close` removes the socket and the note, refuses what nobody has
  answered, gives the replies under way a second, and lets go of the lock.
  Dropping the listener does the same without waiting for replies.

## Where the socket is

On Unix, `<data folder>/ipc/socket`. The path of a socket may have 103 bytes
on macOS and 107 on Linux. If it would be longer, the socket is in
`allmedia-<hash of the data folder>` under the system's temporary folder, or
under `/tmp` if that is too long as well. The lock stays in the data folder
all the same: temporary folders are cleaned, and two processes may be told
different ones (`TMPDIR`).

On Windows, a pipe whose name is a hash of the data folder and the user's
name.

Beside the lock the app leaves a note, `<data folder>/ipc/app`, for those who
look for it. Every start writes a new one before it listens:

```text
{"token":"<32 hexadecimal digits>","address":"…"}
```

`address` is the folder of the socket, or the name of the pipe, so that a
process with another environment finds it. It is left out where the socket is
in the data folder.

## Security

Any program that runs as the same user may connect. Others may not:

- The folder of the socket has mode 0700 and the socket 0600. A folder that
  is a symbolic link, is no folder or belongs to another user is refused, by
  clients too, so nobody else can put a socket there and collect cookies. If
  somebody has opened the folder to others, the app closes it again when it
  starts, and a client refuses it (`FolderProblem::OpenToOthers`).
- A client sends its request only to an app that greets it with the token of
  the note. The token is random and new with every start, and the note can be
  read by the same user only. So a program that takes the name of the socket
  or pipe gets no cookies, also while no app is running.
- On Unix each side asks the system who the other one is, and leaves if it is
  another user.
- On Windows the pipe refuses clients from other machines, and is only opened
  if no pipe of that name exists. Its rights are the system's defaults: other
  users may open it for reading, which gets them nothing, because a client is
  told nothing before it has greeted.
- On Windows the lock, the note and with them the token are as private as the
  data folder: they inherit its rights. A data folder that other users can
  read, such as one directly on a data disk, gives this protection away.
- `Endpoint::new` makes the data folder if there is none, on Unix with mode
  0700. One that is there keeps its rights: it can be a folder of the user's.
- There is no TCP port.

Headers can hold cookies, and links can hold logins and tokens. `Debug`
output, errors and log lines show the names of headers without their values,
and of a link its scheme and host. Titles and file names are not shown.

Of the cookies of a site only their number is shown, not even their names.

The message of a refusal gets the same care: the links, header values and
cookie values of the request are found in it, whatever is in them, and replaced, also where
`{:?}` wrote them. At any other link the message is cut off, because nobody
can tell where a link with spaces in it ends.

**Only whole values are recognised.** With the header `session=s3cr3t; lang=en`
the message `the cookie session=s3cr3t has expired` goes out as it is, so the
app must not put parts of a header or link in a message. An address without a
scheme that was not in the request is not recognised either.

Cookies are taken only from a message that says it is the browser extension's
(`from`). That keeps out a second start and every tool that does not claim to be
a browser. **It is no protection against a program of the same user that means
to deceive:** it can write the same words. What it could reach by that is a
question on the user's screen, which the app never answers itself. And such a
program needs no detour to read cookies, because the browser's own files are
open to it.

What comes in is checked against the limits below and otherwise left as it
is. **A suggested file name is only a suggestion**: it may contain `../`.

## Protocol

Each message is its length, four bytes little-endian, and that many bytes of
JSON, at most 1 MiB. One connection carries one request:

```text
client  {"protocol":"allmedia-ipc","version":1}
app     {"protocol":"allmedia-ipc","version":1,"token":"<that of the note>"}
client  {"request":"add","links":[{"url":"https://…","kind":"caught",
         "page_url":"https://…","page_title":"…",
         "headers":[{"name":"Referer","value":"…"}],"file_name":"…"}],
         "from":{"browser":"edge","version":"0.1.0"}}
app     {"reply":"accepted"}
```

- The other requests are `{"request":"show"}`, which brings the window to the
  front, and `{"request":"ping"}`, which the listener answers without the app.
- Of a link only `url` is required. `kind` says how the browser extension came
  by it: `caught` while a player of the page loaded it, `chosen` by the user on
  the page, or a `download` that the browser had begun.
- `{"request":"cookies","site":"example.com","cookies":[{"name":"…","value":"…",
  "domain":".example.com","hostOnly":false,"path":"/","secure":true,
  "httpOnly":true,"session":false,"expirationDate":1999999999.5}],"from":{…}}`
  hands over the cookies of the site that the user was on, with the fields of
  the browsers' `cookies` interface; `partitionKey` can be there as well. It
  needs a `from` that is understood, and all its cookies have to keep to the
  limits, or none is taken. The app says yes when it asks the user, and does not
  wait for what the user says.
- Every request can have a `from`: the browser extension that sent it, with the
  browser it runs in (`chrome`, `edge`, `chromium`, `firefox` or `other`) and
  its own version, at most 32 digits and dots. The version can be left out, as
  it is for Firefox; with one that is not valid nobody is heard. The app hears of it as
  `Event::Heard`, after a ping too. The listener hands it on without waiting: an app that does
  not keep up misses it, and the client gets its reply all the same. In Rust it
  goes out with `Client::send_from`.
- A `kind` or `from` that is not understood counts as left out. It never costs
  the request, but for that of cookies.
- A link that breaks a limit does not spoil the others. The app never sees
  it, and the reply names it by its place in the request, the first being 1,
  without repeating it:
  `{"reply":"accepted","left_out":[{"number":3,"message":"a link is not valid"}]}`.
  In Rust that is `Reply::AcceptedWithout`. The app adds the links that it
  refused itself while it took others, with `Answer::accept_without`.
- A request that is not taken gets
  `{"reply":"refused","reason":"…","message":"…"}`. The reasons are `declined`
  (the app said no), `invalid` (it breaks a limit, lacks something or has not
  one good link),
  `unknown` (a request that this build does not know) and `unanswered`.
- Unknown fields are ignored, so new ones need no new version. The version
  changes only for what a partner can't skip. Then both sides get an error
  that names the two versions, and no request is sent. The greeting itself,
  and the note, must never change.

`Client::send` fails with `Error::NoReply` when the request was sent and it is
not known what became of it. With every other error the app did not get it.

## Limits

| What | At most |
|---|---|
| A message | 1 MiB |
| Links in a request | 1000 |
| A link, a page link | 16 KiB |
| A page title | 2 KiB |
| A file name | 1 KiB |
| Headers of a link | 64 |
| A header's name, value | 256 bytes, 32 KiB |
| Cookies in a request | 400 |
| A cookie's name and value together | 4 KiB |
| A cookie's path | 1 KiB |
| A cookie's host, the site | 254 bytes |
| The version of the extension | 32 digits and dots |
| Clients at once | 64; more wait in the system's queue |
| Time for a greeting and a request | 3 s together, 250 ms when all places are taken |
| Time for the app to answer | 30 s |

A client that breaks off, sends something else or runs out of time is dropped
and reported as `Event::Dropped`; the others are served meanwhile. When all
places are taken, the client that has kept its request to itself for longest
makes room. Measured on macOS with 400 silent connections: a second launch
handed its link over after 1.4 s.

Links, file names and header names may not contain control characters, nor
header values line breaks. In a cookie no ASCII control character is taken but
a tab, which browsers allow.

The size of the message and the number of links are limits of the request.
So are all of cookies. The others are limits of a link: one that breaks them is left out, and the
request is only refused if no link is left.

## Known limits

- With a data folder whose path is too long for a socket, a cleaner of
  temporary files may take the socket away while the app runs for days. A
  second launch then gets `Error::Unresponsive`. There are still never two
  apps.
- The data folder must be on a disk that supports file locks and, on Unix,
  sockets and modes. Otherwise `claim` fails with `Error::Io`.
- On Windows another user of the machine can guess the name of the pipe and
  open one of that name while no app is running. It gets no request, but the
  app can't start with that data folder as long as that pipe is there:
  `claim` fails with `Error::Io`.
- The crate has only been run on macOS. For Windows and Linux it is compiled
  and has never been run. On Windows that is all of `src/sys/windows.rs`, the
  lock, and replacing the note of an app that crashed. On Linux it is the
  limit of 107 bytes, the wait when the queue of the socket is full, and what
  the system says about a partner that has left already.

## Try it

```text
cargo run -p allmedia-ipc --example hand-over
cargo run -p allmedia-ipc --example hand-over -- https://example.com/file.zip
```

The first one is the app. The second hands it the link and leaves.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
