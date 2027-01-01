//! A log can be given as a file name alone. In a file of its own: it goes to
//! the folder the process is in, and there is one of that.

#![allow(clippy::unwrap_used)]

use std::{env, fs, path::Path};

use allmedia_log::Config;

#[test]
fn a_bare_file_name_is_a_file_in_the_current_folder() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let folder = folder.join(format!("log-bare-name-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let before = env::current_dir().unwrap();
    env::set_current_dir(&folder).unwrap();

    allmedia_log::init(Config::new("app.log")).unwrap();
    tracing::warn!(target: "allmedia_test", "the first line");
    let text = fs::read_to_string(folder.join("app.log")).unwrap();
    assert!(text.contains("the first line"), "{text}");

    env::set_current_dir(before).unwrap();
    fs::remove_dir_all(&folder).unwrap();
}
