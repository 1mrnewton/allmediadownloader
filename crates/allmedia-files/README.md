# allmedia-files

The small rules for an app's own files, each in one place. They are easy to
write and easy to get wrong in one of five copies.

Nothing here is async: every call waits for the disk. On Unix there is no
dependency. On Windows there are two small ones for what only the system can
say, and nothing here uses `unsafe`.

```rust,no_run
use std::{fs::File, io, path::Path};

use allmedia_files::{private, replace, same, small};

# fn f() -> io::Result<()> {
let folder = Path::new("/path/to/app/notes");
private::make_folder(folder)?; // 0700
let note = folder.join("seen.json");
replace::write(&note, b"{}")?; // 0600, and whole or not at all
if let Some(text) = small::read(&note, 64 * 1024)? {
    println!("{} bytes", text.len());
}

let mut options = File::options();
options.write(true).create(true).truncate(false);
let lock = folder.join("lock");
let file = private::for_owner_only(&mut options).open(&lock)?;
file.lock()?;
if !same::is_at(&file, &lock)? {
    // Whoever had the lock before has removed the file: start over.
}
# Ok(())
# }
```

## `private`

- `make_folder` makes a folder that only its owner can open, 0700, and the ones
  above it as the system makes them. One that is there keeps its rights, because
  the user may have let somebody in. A link in its place is an error.
- `make_chosen_folder` is for a folder whose place is the user's choice. People
  put a link there to keep it on another disk, so that is fine.
- `make_one_folder` makes none above it.
- `for_owner_only` gives the files that an `OpenOptions` makes the rights 0600
  from the start.
- `close_to_others` and `close_folder_to_others` take the rights of others away
  from what is there. The second one does not follow a link.

On Windows a file has the rights of its folder, and the folders of a user's
profile are closed to other users. Nothing here changes rights there. If the
user puts the folder somewhere else, it is as open as that place is.

Between looking at a folder and using it somebody could exchange it, if the
folder it is in is open to others. These calls are for folders in a place of the
user's own, not in `/tmp`.

## `replace`

- `write` writes a file beside the old one, waits until the disk has it, and
  renames it. A program that ends in the middle leaves the old file as it was,
  and beside it a file that ends in `.new` (`UNFINISHED`).
- `rename` and `remove` try again on Windows for about a second while another
  program, a virus scanner mostly, holds the file. After that the error is the
  answer. Windows gives the same error where rights are missing, so that takes a
  second there as well.

## `small`

`read` gives all of a file up to a limit. A larger one is an error and not a
text that was cut, and no file is `None`.

## `same`

- `is_same` says whether two paths lead to one file or folder.
- `is_at` says whether an open file still has the name it was opened by.
- `is_removal` says whether an error is what one gets in a folder that somebody
  is removing.

A file is known by its disk and its number there. On ReFS, a file system of
Windows servers, numbers are longer than what is compared here, so in theory two
files could look like one.

## `places`

Where All Media Downloader keeps its data and saves downloads, for the app, its
command line and the browser's helper. The table is in the module's
documentation. Other apps have no use for this module.

## Licence

MIT or Apache-2.0, at your option.
