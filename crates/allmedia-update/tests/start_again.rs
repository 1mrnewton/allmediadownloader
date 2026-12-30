//! The whole way of an update with real processes: an old version finds a new
//! one, puts it in place and has it start, and the new one begins only after
//! the old one has ended.
//!
//! This program is all three: the test, the old version and the new one. The
//! app is an AppImage, which is one file that any Unix can replace and run.

#[cfg(unix)]
#[path = "support/mod.rs"]
#[allow(dead_code, unreachable_pub)]
mod support;

#[cfg(unix)]
fn main() {
    unix::main();
}

/// Nothing starts the new version there but its installer.
#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod unix {
    #![allow(clippy::unwrap_used)]

    use std::{
        env,
        fs::{self, File},
        future::pending,
        io::{BufRead, BufReader, Read},
        os::unix::process::parent_id,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    use allmedia_update::{AppImage, Install, Running, System, Updates, wait_for_old_version};

    use super::support::{self, Site, available};

    /// No shell may see these.
    const FOLDER: &str = "a 'folder' of $(touch gone)";
    const APP: &str = "An \"app\" `x` & more.AppImage";
    const ARGS: [&str; 4] = ["--from the old one", "$(touch gone)", "\"'", ""];

    const ROLE: &str = "ALLMEDIA_UPDATE_TEST_ROLE";
    const PLACE: &str = "ALLMEDIA_UPDATE_TEST_PLACE";
    const SOURCE: &str = "ALLMEDIA_UPDATE_TEST_SOURCE";
    const KEY: &str = "ALLMEDIA_UPDATE_TEST_KEY";

    /// Longer than anything here takes, also on a busy machine.
    const LONG: Duration = Duration::from_secs(120);

    pub(super) fn main() {
        if env::var_os(ROLE).is_none() {
            // Not asked for by name: `cargo test some_other_test`.
            let asked = env::args().skip(1).find(|arg| !arg.starts_with('-'));
            if asked.is_none_or(|name| "the_new_version_waits".contains(&name)) {
                the_new_version_waits();
                println!("test the_new_version_waits ... ok");
            }
            return;
        }
        // The old version is run from where cargo built it, and the new one
        // from its place.
        let place = PathBuf::from(env::var_os(PLACE).unwrap());
        let is_new = env::current_exe().unwrap().canonicalize().unwrap()
            == place.join(FOLDER).join(APP).canonicalize().unwrap();
        if is_new && env::args().any(|arg| arg.starts_with("--after-update=")) {
            println!("new: started, and about to wait");
        }
        wait_for_old_version();
        match is_new {
            true => new_version(&place),
            false => old_version(&place),
        }
    }

    /// Holds a lock for as long as it lives, and ends when it is told to.
    fn old_version(place: &Path) {
        let lock = File::create(place.join("lock")).unwrap();
        lock.lock().unwrap();
        fs::write(place.join("old"), std::process::id().to_string()).unwrap();

        let app = place.join(FOLDER).join(APP);
        let running = Running {
            version: "0.1.0".parse().unwrap(),
            system: Some(System::LinuxX86_64),
            program: place.join("mounted/usr/lib/app"),
            appimage: Some(AppImage {
                file: app,
                folder: place.join("mounted"),
            }),
            programs: None,
        };
        let source = env::var(SOURCE).unwrap().parse().unwrap();
        let folder = place.join("updates");
        let mut config = support::config(&folder, &source, &support::test_key());
        config.keys = vec![env::var(KEY).unwrap().parse().unwrap()];
        let updates = Updates::new(config);
        let work = async {
            let release = available(updates.check().await);
            let got = updates.download(&release, |_| {}, pending()).await;
            got.unwrap();
            let ready = updates.ready().await.unwrap().unwrap();
            let plan = Install::plan(&ready, &running).unwrap();
            plan.carry_out().await.unwrap()
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let installed = runtime.block_on(work);
        installed.start_again(ARGS).unwrap();
        println!("old: done");

        // The gate. Everything that belongs to this process stays open.
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
        println!("old: ends");
        std::mem::forget(lock);
    }

    /// Tells what it finds.
    fn new_version(place: &Path) {
        let old = fs::read_to_string(place.join("old")).unwrap();
        let has_ended = File::open(place.join("lock")).unwrap().try_lock().is_ok();
        let is_orphan = parent_id().to_string() != old;
        println!("new: the old one has ended: {}", has_ended && is_orphan);
        let args: Vec<_> = env::args().skip(1).collect();
        println!("new: {args:?}");
        // The pipe is not its input: this is empty, and ends at once.
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
        println!("new: ends");
    }

    fn the_new_version_waits() {
        let program = env::current_exe().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        // The new version is this program, too.
        let site = runtime.block_on(Site::with("start-again", fs::read(&program).unwrap()));
        let link = site
            .server
            .add_body("/app.AppImage", site.file.to_vec(), "\"a\"");
        let url = site.server.url_for("/app.AppImage");
        site.publishes_json(2, &site.manifest_for("0.2.0", &url, &link));

        let place = &site.folder.0;
        let app = place.join(FOLDER).join(APP);
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::create_dir_all(place.join("mounted/usr/lib")).unwrap();
        fs::write(place.join("mounted/usr/lib/app"), "").unwrap();
        fs::write(&app, "version 0.1.0").unwrap();

        let mut old = Command::new(&program)
            .current_dir(place)
            .env(ROLE, "app")
            .env(PLACE, place)
            .env(SOURCE, site.url().as_str())
            .env(KEY, site.key.public().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // The new one writes to the same pipe, so this ends with the last of
        // the two.
        let said = BufReader::new(old.stdout.take().unwrap());
        let (tell, told) = mpsc::channel();
        thread::spawn(move || {
            for line in said.lines() {
                let _ = tell.send(line.unwrap());
            }
        });
        let next = || told.recv_timeout(LONG).unwrap();

        // Both are there, and the new one has nothing left to do but wait.
        let mut both = [next(), next()];
        both.sort();
        assert_eq!(both, ["new: started, and about to wait", "old: done"]);
        // Nothing is said in this time. Were it too short, a new version that
        // does not wait would still be found out by the lock.
        assert_eq!(told.recv_timeout(Duration::from_millis(300)).ok(), None);
        drop(old.stdin.take());
        assert_eq!(next(), "old: ends");
        assert_eq!(next(), "new: the old one has ended: true");
        assert_eq!(next(), format!("new: {ARGS:?}"));
        assert_eq!(next(), "new: ends");
        assert!(old.wait().unwrap().success());

        assert_eq!(fs::read(&app).unwrap(), *site.file);
        let beside = fs::read_dir(app.parent().unwrap()).unwrap().count();
        assert_eq!(beside, 1, "nothing left over, and no shell was there");
        assert!(!place.join("gone").exists());
    }
}
