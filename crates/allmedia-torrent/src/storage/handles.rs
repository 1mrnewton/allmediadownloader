//! The files that are open, and reading and writing them at a place.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::ops::Deref;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use super::Error;

/// One of the files a torrent has on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Key {
    /// A file of the torrent, by its number.
    File(usize),
    /// The side file.
    Parts,
}

/// Keeps files open between blocks, up to a limit, and shares each among the
/// threads that use it.
///
/// Whoever holds a [`Handle`] must let it go before asking for another:
/// when all are in use, [`get`](Self::get) waits for one.
#[derive(Debug)]
pub(super) struct Handles {
    state: Mutex<State>,
    /// Told whenever a file is no longer in use.
    released: Condvar,
    limit: usize,
}

#[derive(Debug, Default)]
struct State {
    open: HashMap<Key, Open>,
    /// Counts requests, to find the file that has not been used longest.
    clock: u64,
    /// The files written to since they were last flushed to the disk.
    written: HashSet<Key>,
}

#[derive(Debug)]
struct Open {
    file: Arc<File>,
    writable: bool,
    users: usize,
    last_used: u64,
}

/// An open file, in use until this is dropped.
#[derive(Debug)]
pub(super) struct Handle<'a> {
    file: Arc<File>,
    key: Key,
    /// Whether it is there to be written to.
    writes: bool,
    handles: &'a Handles,
}

impl Handles {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            state: Mutex::default(),
            released: Condvar::new(),
            limit: limit.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing here leaves the state half changed if it panics.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The file `key`, for reading or for reading and writing. `open` opens
    /// it if it is not open that way; it gives `None`, and so does this, if
    /// there is no such file.
    ///
    /// A file got for writing counts as written to once the handle is let go.
    pub(super) fn get(
        &self,
        key: Key,
        write: bool,
        open: impl FnOnce() -> Result<Option<File>, Error>,
    ) -> Result<Option<Handle<'_>>, Error> {
        self.get_for(key, write, write, open)
    }

    /// The file `key`, to flush it. Windows only does that for a file that
    /// is open for writing, but nothing is written here, so the file does not
    /// count as written to.
    pub(super) fn get_to_sync(
        &self,
        key: Key,
        open: impl FnOnce() -> Result<Option<File>, Error>,
    ) -> Result<Option<Handle<'_>>, Error> {
        self.get_for(key, true, false, open)
    }

    fn get_for(
        &self,
        key: Key,
        writable: bool,
        writes: bool,
        open: impl FnOnce() -> Result<Option<File>, Error>,
    ) -> Result<Option<Handle<'_>>, Error> {
        let mut state = self.lock();
        loop {
            let in_the_way = match state.open.get(&key) {
                Some(open) if open.writable || !writable => break,
                // Open for reading only: closed first, as soon as it can be.
                Some(open) => (open.users == 0).then_some(key),
                None if state.open.len() < self.limit => {
                    let Some(file) = open()? else {
                        return Ok(None);
                    };
                    let open = Open {
                        file: Arc::new(file),
                        writable,
                        users: 0,
                        last_used: 0,
                    };
                    state.open.insert(key, open);
                    break;
                }
                None => state
                    .open
                    .iter()
                    .filter(|(_, open)| open.users == 0)
                    .min_by_key(|(_, open)| open.last_used)
                    .map(|(key, _)| *key),
            };
            match in_the_way {
                Some(key) => {
                    state.open.remove(&key);
                }
                None => {
                    state = self
                        .released
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        state.clock += 1;
        let now = state.clock;
        Ok(state.open.get_mut(&key).map(|open| {
            open.users += 1;
            open.last_used = now;
            Handle {
                file: open.file.clone(),
                key,
                writes,
                handles: self,
            }
        }))
    }

    /// Closes every file that is not in use.
    pub(super) fn close_idle(&self) {
        self.lock().open.retain(|_, open| open.users > 0);
    }

    /// Closes one file and forgets that it was written to, because it is
    /// about to be deleted. A handle somebody still has is of no account any
    /// more, also if a new file gets the same key.
    pub(super) fn forget(&self, key: Key) {
        let mut state = self.lock();
        state.open.remove(&key);
        state.written.remove(&key);
    }

    /// The files written to since this was last called.
    pub(super) fn take_written(&self) -> HashSet<Key> {
        std::mem::take(&mut self.lock().written)
    }

    /// Puts files back that [`take_written`](Self::take_written) gave.
    pub(super) fn put_back_written(&self, keys: impl IntoIterator<Item = Key>) {
        self.lock().written.extend(keys);
    }
}

impl Deref for Handle<'_> {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for Handle<'_> {
    fn drop(&mut self) {
        let mut state = self.handles.lock();
        let open = state.open.get_mut(&self.key);
        // Another file, or none, if this one was forgotten meanwhile.
        if let Some(open) = open.filter(|open| Arc::ptr_eq(&open.file, &self.file)) {
            open.users -= 1;
            if self.writes {
                // Now and not when it was got: a flush in between may have
                // come before the bytes.
                state.written.insert(self.key);
            }
        }
        drop(state);
        self.handles.released.notify_all();
    }
}

/// Writes all of `data` at `offset`, without a shared position in the file.
#[cfg(unix)]
pub(super) fn write_all_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(data, offset)
}

/// Writes all of `data` at `offset`, whatever the position in the file is.
#[cfg(windows)]
pub(super) fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        match file.seek_write(data, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => {
                data = &data[written..];
                offset += written as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Fills `buffer` from `offset` on. False if the file ends before that.
pub(super) fn read_all_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<bool> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;

    while !buffer.is_empty() {
        #[cfg(unix)]
        let result = file.read_at(buffer, offset);
        #[cfg(windows)]
        let result = file.seek_read(buffer, offset);
        match result {
            Ok(0) => return Ok(false),
            Ok(read) => {
                buffer = &mut buffer[read..];
                offset += read as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Opens a file that is certainly there, for reading.
    fn some_file() -> Result<Option<File>, Error> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        File::open(path)
            .map(Some)
            .map_err(|error| Error::io(path, error))
    }

    fn open_count(handles: &Handles) -> usize {
        handles.lock().open.len()
    }

    #[test]
    fn the_file_unused_longest_is_closed_first() {
        let handles = Handles::new(2);
        let opened = AtomicUsize::new(0);
        let get = |file| {
            let handle = handles.get(Key::File(file), false, || {
                opened.fetch_add(1, Ordering::Relaxed);
                some_file()
            });
            assert!(handle.unwrap().is_some());
        };
        get(0);
        get(1);
        get(0);
        assert_eq!(opened.load(Ordering::Relaxed), 2);
        get(2);
        get(0);
        assert_eq!(opened.load(Ordering::Relaxed), 3);
        get(1);
        assert_eq!(opened.load(Ordering::Relaxed), 4);
        assert_eq!(open_count(&handles), 2);
    }

    #[test]
    fn many_threads_never_open_more_than_the_limit() {
        let handles = Handles::new(3);
        std::thread::scope(|scope| {
            for thread in 0..12 {
                let handles = &handles;
                scope.spawn(move || {
                    for round in 0..200 {
                        let key = Key::File((thread * 7 + round) % 20);
                        let write = round % 3 == 0;
                        let handle = handles.get(key, write, some_file).unwrap();
                        assert!(handle.is_some());
                        assert!(open_count(handles) <= 3);
                    }
                });
            }
        });
        handles.close_idle();
        assert_eq!(open_count(&handles), 0);
    }

    #[test]
    fn a_file_open_for_reading_is_opened_again_to_write() {
        let handles = Handles::new(4);
        drop(handles.get(Key::Parts, false, some_file).unwrap());
        assert!(handles.take_written().is_empty());
        let mut opened = false;
        let handle = handles.get(Key::Parts, true, || {
            opened = true;
            some_file()
        });
        drop(handle.unwrap());
        assert!(opened);
        // And that one serves for reading too.
        let handle = handles.get(Key::Parts, false, || panic!("it is open"));
        drop(handle.unwrap());
        assert_eq!(handles.take_written(), HashSet::from([Key::Parts]));
    }

    #[test]
    fn a_file_is_to_be_flushed_once_it_was_written_to() {
        let handles = Handles::new(4);
        let writing = handles.get(Key::Parts, true, some_file).unwrap();
        // The bytes may still be on their way.
        assert!(handles.take_written().is_empty());
        drop(writing);
        assert_eq!(handles.take_written(), HashSet::from([Key::Parts]));
        // Flushing it is not writing to it, whether it is open or not.
        drop(handles.get_to_sync(Key::Parts, some_file).unwrap());
        handles.close_idle();
        drop(handles.get_to_sync(Key::Parts, some_file).unwrap());
        assert!(handles.take_written().is_empty());
    }

    #[test]
    fn a_handle_of_a_forgotten_file_does_not_touch_the_next_one() {
        let handles = Handles::new(4);
        let get = |write| handles.get(Key::Parts, write, some_file).unwrap().unwrap();
        let users = || handles.lock().open.get(&Key::Parts).map(|open| open.users);
        let old = get(true);
        handles.forget(Key::Parts);
        let new = get(false);
        drop(old);
        assert_eq!(users(), Some(1));
        assert!(handles.take_written().is_empty());
        drop(new);
        assert_eq!(users(), Some(0));
    }

    #[test]
    fn a_file_that_is_not_there_is_not_kept() {
        let handles = Handles::new(4);
        let handle = handles.get(Key::File(0), false, || Ok(None)).unwrap();
        assert!(handle.is_none());
        assert_eq!(open_count(&handles), 0);
    }

    #[test]
    fn reading_past_the_end_is_told_apart() {
        let file = some_file().unwrap().unwrap();
        let length = file.metadata().unwrap().len();
        let mut buffer = [0; 9];
        assert!(read_all_at(&file, &mut buffer, 0).unwrap());
        assert_eq!(&buffer, b"[package]");
        assert!(!read_all_at(&file, &mut buffer, length - 8).unwrap());
        assert!(read_all_at(&file, &mut buffer, length - 9).unwrap());
    }
}
