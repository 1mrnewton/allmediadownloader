//! How much memory this process has in use.

use std::{
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

/// The memory of this process that is in use, in bytes. Zero on Windows,
/// which has no `ps`.
pub(crate) fn in_use() -> usize {
    if !cfg!(unix) {
        return 0;
    }
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("run ps");
    let kilobytes = String::from_utf8_lossy(&output.stdout);
    kilobytes.trim().parse::<usize>().expect("a number") * 1024
}

struct Over<'a>(&'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The most this process has in use while `work` runs.
pub(crate) fn most_in_use(work: impl FnOnce()) -> usize {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let mut most = 0;
            while !done.load(Ordering::SeqCst) {
                most = most.max(in_use());
                thread::sleep(Duration::from_millis(10));
            }
            most
        });
        // Also when the work panics, or the watcher would go on for ever.
        let over = Over(&done);
        work();
        drop(over);
        watcher.join().expect("watched")
    })
}
