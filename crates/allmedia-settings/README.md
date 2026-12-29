# allmedia-settings

The app's settings as plain data: what can be set, with defaults and limits,
the rules for categories and for the schedule, and the JSON they are saved as.

It stores nothing, acts on nothing and reads no clock. The core does that, and
the settings window shows the same values.

```rust
use std::path::Path;

use allmedia_settings::{Change, Days, Moment, Settings, Slot, Time, next_change, slot_at};

// What was saved, or nothing yet. There always are settings.
let (mut settings, problems) = Settings::from_json(r#"{"connections": 99, "theme": "dark"}"#);
assert_eq!(problems[0].to_string(), "`connections` can't be 99: it goes from 1 to 32");
assert_eq!(settings.connections, 8);

// One change at a time. It returns the one that takes it back.
let night = Slot {
    days: Days::WEEKDAYS,
    start: Time::parse("22:00").unwrap(),
    stop: Time::parse("7").unwrap(),
    limit: None,
};
settings.apply(Change::Times(vec![night]))?;
let back = settings.apply(Change::Connections(4))?;
assert_eq!(back, Change::Connections(8));
assert!(settings.apply(Change::Connections(0)).is_err());

// Where a file goes. The system's Downloads folder is for the caller to know.
let folder = settings.folder_for(Path::new("/home/ama/Downloads"), "clip.mp4", None);
assert_eq!(folder, Path::new("/home/ama/Downloads/Video"));

// What the schedule says on a Monday at 21:00, and for how long.
let now = Moment::new(0, Time::parse("21:00").unwrap());
assert_eq!(slot_at(&settings.times, now), None);
assert_eq!(next_change(&settings.times, now).unwrap().as_secs(), 60 * 60);

let saved = settings.to_json();
assert_eq!(Settings::from_json(saved).0, settings);
# Ok::<(), allmedia_settings::Invalid>(())
```

## The settings

`Settings` is read like a struct (`settings.connections`) and changed only with
`apply`, which checks the value. So there is never one in it that a setting
can't have, and what is saved can always be read again. Two writers that send
changes do not overwrite each other's settings.

A new setting is one entry in the table in `src/values.rs`. The compiler then
asks what is wrong with its values, in `src/check.rs`.

- **Folders.** `save_to` is `None` until the user chooses a folder; the system's
  Downloads folder counts until then. The folder of a category is a whole path
  or one inside of the download folder. The standard ones are inside, so they go
  along when the download folder is changed.
- **Quality.** A choice of the app is saved by its name (`best`, `up_to`,
  `compatible`, `audio`), anything else as a format selector. What a name means
  in the selector's language, and whether a selector is one, is for the caller:
  `allmedia_extract::Preset` and `Selector`.
- **Speeds** are in KB/s, and a KB has 1024 bytes.
- **Torrents.** `torrent_port` is `None` until somebody chooses a port and saves
  it. The ratio of `seed_ratio` is in tenths, so that settings can be compared.

- **The command** after a download is kept as it was typed. `read_command` makes
  it a program and its arguments: white space divides, and what stands between
  two `"` or two `'` belongs together. No shell reads it, and nothing else in it
  has a meaning, `\` and `$` included. A quote without its second one is refused.

## The JSON

One object with a field for each setting. Every field may be missing.

```json
{
  "version": 1,
  "connections": 8,
  "limit_download": { "on": false, "kbs": 1024 },
  "default_quality": { "up_to": 1080 },
  "times": [{ "days": ["mon", "fri"], "start": "22:00", "stop": "07:00", "limit": null }],
  "categories": [{ "name": "Video", "kind": "video", "types": ["mp4"], "sites": [], "folder": "Video" }]
}
```

- A field that is missing has its default. One that is wrong too, and it is
  reported with its name and what it was. Of a list only the entries that are
  wrong are left out, so one of them does not cost all categories.
- A category whose `kind` is not known has the kind `other`, and is saved with
  that from then on. The kind only picks the glyph, so this is no problem to
  report, and the rules and the folder stay as they are.
- A field with a name that is not known is kept, byte for byte: a newer version
  wrote it. This does not go for more facts within a category, a row of the
  schedule or a speed limit (`limit_download`, `limit_upload`). A later version
  puts those into a field of their own.
- What is no JSON object, or has more than 1 MiB, gives the defaults and one
  problem. `apply` refuses what would make the settings longer than that.
- `version` is for settings that move. A new setting needs no new version, and
  one whose values change their form gets a new name. Settings from a newer
  version keep its number.
- A problem says what the value was, and that can be private: a path, a command.

## The schedule

`slot_at` says which row counts at a moment, and without one nothing downloads.
`next_change` says how long until that changes, so that the caller can sleep.
It counts by the clock on the wall, and those are set twice a year in much of
the world. So the caller does two things:

1. When the time is over, it asks again and assumes nothing. In autumn it wakes
   an hour early, finds nothing new and waits for the hour that is left.
2. It asks again after a few minutes in any case. In spring it would otherwise
   be up to an hour late, once. This also helps when the computer slept or the
   user has set the clock.

Then an hour that comes twice has its rows twice, one that is left out has none,
and the schedule is never wrong for longer than those few minutes.
`tests/next_change.rs` follows such a caller through both nights.

The limit of a row and the general one (`limit_download`) both count: of those
that are on, the smaller. So a row can make downloads slower than usual and
never faster. Without a row's limit the general one is all there is, and the
other way round. `slower` is that rule.

## Limits

- A site with letters beyond ASCII is kept as it is typed (`bücher.example`).
  Links hold another form of it (`xn--bcher-kva.example`), so the caller has to
  turn a host back before it asks for its category.
- Paths are saved as text. One that is not Unicode, which Linux allows, is
  refused.

## The copies in the desktop

The settings window still has what this crate was made from, under
`apps/allmedia-desktop/src/settings/`:

| File | Here | What differs |
|---|---|---|
| `times.rs`, all of it | `src/schedule.rs` | `slot_at` takes a `Moment` |
| `categories.rs`, all of it | `src/categories.rs` | `standard()` needs no folder; `Category::folder` returns a path of its own; `Category::default()` instead of `new()`; a `FileKind` that the window maps to that of its theme; `read_sites` takes `www.a` and `www.com` as sites, which the window refuses, reads `www.www.a.com` the same however often, and makes capitals beyond ASCII small (`Σ.a` is `σ.a`), or refuses them where that is no host (`İ.a`) |
| `values.rs`: the enums, `Limit`, `SettingsValues`, `Change`, the least and the most of each `Numbers` | `src/values.rs`, `src/check.rs` | `apply` can refuse; `save_to` can be `None`; `Quality` instead of the sheet's `Preset`; `ThemeChoice` is mapped like `FileKind` |

`Row`, reading and stepping typed numbers, and `Reported` in `values.rs` belong to
the window and stay there.
