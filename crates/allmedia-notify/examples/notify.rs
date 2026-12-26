//! Shows one notification, three seconds after it starts, and keeps the
//! computer awake for ten more.
//!
//! On macOS a program without an app bundle can't show any, and says so.
//! `examples/bundle.sh` makes a bundle of this one. The first time, macOS asks
//! whether "Notify Example" may show notifications.

use std::{
    sync::mpsc::{self, TryRecvError},
    time::Duration,
};

use allmedia_notify::{App, Awake, Event, Note, Notifier, Shows, System};

/// Not the app's own id: the answer to macOS's question is this example's.
const APP: App = App {
    name: "Notify Example",
    id: "io.github.1mrnewton.allmediadownloader.notify-example",
};

fn main() {
    let guard = Awake::new(APP).hold("Example of allmedia-notify");

    let system = System::new(APP).on_click(|| println!("Clicked."));
    let (says, said) = mpsc::channel();
    let notifier = Notifier::start(move |note: Note| {
        let shown = system.show(note);
        // Nobody listens any more once `main` is over.
        let _ = says.send(shown.clone());
        shown
    });
    notifier.event(Event::Finished {
        name: "ubuntu-26.04-desktop-amd64.iso".to_owned(),
        size: Some(1_524_713_390),
    });
    loop {
        match said.try_recv() {
            Ok(Ok(())) => println!("Shown."),
            Ok(Err(why)) => println!("Not shown: {why}."),
            Err(TryRecvError::Disconnected) => println!("Not shown: the thread is gone."),
            Err(TryRecvError::Empty) => {
                main_thread_runs_for(Duration::from_millis(100));
                continue;
            }
        }
        break;
    }

    println!("Awake for ten seconds. On macOS `pmset -g assertions` lists it.");
    main_thread_runs_for(Duration::from_secs(10));
    drop(guard);
}

/// The main thread of an app runs a loop that takes the system's calls. macOS
/// makes one there before it shows a notification of the program in front, and
/// doesn't show it without an answer.
#[cfg(target_os = "macos")]
fn main_thread_runs_for(time: Duration) {
    use objc2_foundation::{NSDate, NSRunLoop};

    let until = NSDate::dateWithTimeIntervalSinceNow(time.as_secs_f64());
    NSRunLoop::mainRunLoop().runUntilDate(&until);
}

#[cfg(not(target_os = "macos"))]
fn main_thread_runs_for(time: Duration) {
    std::thread::sleep(time);
}
