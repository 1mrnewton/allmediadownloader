//! Installs with the programs that macOS brings, on small apps made here and
//! signed by nobody. Everything is in a folder of the test, and every image is
//! detached when it ends, also if it fails.

#![allow(clippy::unwrap_used)]

use std::{process::Command, thread};

use allmedia_net::{Net, NetConfig};

use super::{
    tests::{APP, ID, Mac, content, end_here, make_app, names, needs_os},
    tools::Said,
    *,
};
use crate::{Config, OsVersion};

/// The image of the update in `Mac`.
const IMAGE: &str = "update-0.2.0-x.dmg";

/// Detaches what a failed test left, before `Mac` deletes its folder.
struct RealMac(Mac);

impl RealMac {
    /// Both apps are signed, and `change` is made to the content of the image
    /// after that.
    fn new(name: &str, change: impl Fn(&Mac)) -> Self {
        let mac = Self(Mac::new(&format!("real-{name}")));
        for (app, version) in [(mac.0.app(), "0.1.0"), (mac.0.theirs(), "0.2.0")] {
            fs::remove_dir_all(&app).unwrap();
            make_app(&app, ID, version, None);
            sign(&app);
        }
        // As in a real one.
        std::os::unix::fs::symlink("/Applications", mac.0.0.join("image/Applications")).unwrap();
        change(&mac.0);
        let file = mac.0.updates().join(IMAGE);
        fs::remove_file(&file).unwrap();
        run(Command::new(tools::HDIUTIL)
            .args(["create", "-quiet", "-fs", "HFS+", "-format", "UDZO"])
            .args(["-volname", "Update", "-srcfolder"])
            .args([&mac.0.0.join("image"), &file]));
        mac
    }

    fn install(&self) -> Result<Installed, InstallError> {
        let plan = Install::plan(&self.0.ready(), &self.0.running())?;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(plan.carry_out())
    }

    /// The version that runs after the update tidies up.
    fn clean(&self) {
        let net = Net::new(&NetConfig::default()).unwrap();
        let mut running = self.0.running();
        running.version = "0.2.0".parse().unwrap();
        let config = Config::new(net, self.0.updates(), running.version.clone());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let app = Updates::new(config);
        runtime.block_on(app.clean_after(&running)).unwrap();
    }

    /// What `hdiutil` knows of images in the folder of this test.
    fn is_attached(&self) -> bool {
        let folder = self.0.0.canonicalize().unwrap();
        run(Command::new(tools::HDIUTIL).arg("info")).contains(folder.to_str().unwrap())
    }
}

impl Drop for RealMac {
    fn drop(&mut self) {
        let _ = image::tidy(&Real, &self.0.updates());
    }
}

/// Runs one of the three programs on what this test made.
fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command:?}: {errors}");
    String::from_utf8(output.stdout).unwrap()
}

/// Seals an app without any certificate, as every build of a developer is.
fn sign(app: &Path) {
    let resources = app.join("Contents/Resources");
    fs::create_dir_all(&resources).unwrap();
    fs::write(resources.join("Licences.txt"), "free").unwrap();
    run(Command::new(tools::CODESIGN)
        .args(["--force", "--sign", "-"])
        .arg(app));
}

#[test]
fn an_app_is_replaced_from_a_real_image() {
    let mac = RealMac::new("whole", |mac| {
        // No more than there is.
        let this = OsVersion::current().unwrap();
        needs_os(&mac.theirs(), &this.to_string());
        sign(&mac.theirs());
    });
    let new = content(&mac.0.theirs());
    let _ = mac.install().unwrap();
    assert!(content(&mac.0.app()) == new);
    assert!(!mac.is_attached());
    assert_eq!(names(&mac.0.updates()), [IMAGE]);
    bundle::check_seal(&Real, &mac.0.app(), None).unwrap();

    let aside = format!(".{APP}.update-old");
    assert_eq!(names(&mac.0.0.join("apps")), [aside.as_str(), APP]);
    mac.clean();
    assert_eq!(names(&mac.0.0.join("apps")), [APP]);
    assert_eq!(names(&mac.0.updates()), [""; 0]);
    assert!(content(&mac.0.app()) == new);
}

#[test]
fn a_real_image_with_something_else_in_it_is_refused() {
    type Change = fn(&Mac);
    type Expected = fn(&InstallError) -> bool;
    let cases: [(&str, Change, Expected); 6] = [
        (
            "other-id",
            |mac| {
                make_app(&mac.theirs(), "example.other", "0.2.0", None);
                sign(&mac.theirs());
            },
            |e| matches!(e, InstallError::OtherApp(_)),
        ),
        (
            "lower",
            |mac| {
                make_app(&mac.theirs(), ID, "0.0.9", None);
                sign(&mac.theirs());
            },
            |e| matches!(e, InstallError::NotNewer { .. }),
        ),
        (
            // One byte of a file that the seal covers.
            "broken",
            |mac| {
                let file = mac.theirs().join("Contents/Resources/Licences.txt");
                fs::write(file, "tree").unwrap();
            },
            |e| matches!(e, InstallError::BrokenSeal(_)),
        ),
        (
            "two",
            |mac| {
                let second = mac.0.join("image/Second.app");
                make_app(&second, ID, "0.2.0", None);
                sign(&second);
            },
            |e| matches!(e, InstallError::SeveralApps),
        ),
        (
            "no-app",
            |mac| fs::remove_dir_all(mac.theirs()).unwrap(),
            |e| matches!(e, InstallError::NoApp),
        ),
        (
            "newer-os",
            |mac| {
                needs_os(&mac.theirs(), "999.1");
                sign(&mac.theirs());
            },
            |e| matches!(e, InstallError::NeedsOs { min, this } if min.to_string() == "999.1" && *this == OsVersion::current()),
        ),
    ];
    // Side by side, because making an image is mostly waiting.
    thread::scope(|scope| {
        for (name, change, expected) in cases {
            scope.spawn(move || {
                let mac = RealMac::new(name, change);
                let error = mac.install().unwrap_err();
                assert!(expected(&error), "{name}: {error:?}");
                assert!(!mac.is_attached(), "{name}");
                mac.0.is_untouched();
            });
        }
    });
}

/// A disk of 5 MB where the folder of the app is, for as long as this lives.
struct SmallDisk(PathBuf);

impl SmallDisk {
    fn new(mac: &Mac) -> Self {
        let file = mac.0.join("small.dmg");
        run(Command::new(tools::HDIUTIL)
            .args(["create", "-quiet", "-size", "5m", "-fs", "HFS+"])
            .args(["-volname", "Small"])
            .arg(&file));
        fs::remove_dir_all(mac.app()).unwrap();
        let disk = Self(mac.0.join("apps"));
        run(Command::new(tools::HDIUTIL)
            .args(["attach", "-nobrowse", "-noautoopen", "-mountpoint"])
            .args([&disk.0, &file]));
        disk
    }
}

impl Drop for SmallDisk {
    fn drop(&mut self) {
        let mut detach = Command::new(tools::HDIUTIL);
        let _ = detach.args(["detach", "-force"]).arg(&self.0).output();
    }
}

#[test]
fn a_disk_that_is_really_full_is_named_as_the_reason() {
    let mac = RealMac::new("full", |mac| {
        // Nothing that the disk could make smaller.
        let mut big = vec![0; 8 << 20];
        let mut random = File::open("/dev/urandom").unwrap();
        io::Read::read_exact(&mut random, &mut big).unwrap();
        fs::write(mac.theirs().join("Contents/Resources/big"), big).unwrap();
        sign(&mac.theirs());
    });
    let _disk = SmallDisk::new(&mac.0);
    make_app(&mac.0.app(), ID, "0.1.0", None);
    sign(&mac.0.app());
    let old = content(&mac.0.app());
    let error = mac.install().unwrap_err();
    assert!(
        matches!(&error, InstallError::Files(Error::Folder { source, .. })
            if source.kind() == io::ErrorKind::StorageFull),
        "{error:?}"
    );
    assert!(content(&mac.0.app()) == old);
    let apps = names(&mac.0.0.join("apps"));
    assert!(
        !apps.iter().any(|name| name.contains("update-")),
        "{apps:?}"
    );
}

#[test]
fn what_is_no_image_is_refused_and_nothing_stays() {
    let mac = Mac::new("real-no-image");
    let plan = Install::plan(&mac.ready(), &mac.running());
    let error = plan.unwrap().work().unwrap_err();
    // The app of `Mac` has no seal, which is no reason to stop.
    assert!(
        matches!(&error, InstallError::Tool { program, .. } if program == Path::new(tools::HDIUTIL)),
        "{error:?}"
    );
    mac.is_untouched();
}

/// Nobody but Apple can make a signature that passes for one of a team.
#[test]
fn an_app_without_a_certificate_is_of_no_team() {
    let mac = Mac::new("real-team");
    let app = mac.0.join("apps/A.app");
    make_app(&app, ID, "0.1.0", None);
    assert_eq!(bundle::team_of(&Real, &app).unwrap(), None);
    let error = bundle::check_seal(&Real, &app, None).unwrap_err();
    assert!(matches!(error, InstallError::BrokenSeal(_)), "{error:?}");

    sign(&app);
    assert_eq!(bundle::team_of(&Real, &app).unwrap(), None);
    bundle::check_seal(&Real, &app, None).unwrap();
    let error = bundle::check_seal(&Real, &app, Some("TEAM123456")).unwrap_err();
    assert!(matches!(error, InstallError::OtherTeam), "{error:?}");
}

/// The real programs, and the end of the process after a step.
#[derive(Debug)]
struct Cut(Step);

impl Tools for Cut {
    fn run(&self, program: &Path, args: &[&OsStr]) -> io::Result<Said> {
        Real.run(program, args)
    }

    fn start(&self, program: &Path, args: &[&OsStr], input: Stdio) -> io::Result<()> {
        Real.start(program, args, input)
    }

    fn reached(&self, step: Step) {
        if step == self.0 {
            end_here();
        }
    }
}

const FOLDER: &str = "ALLMEDIA_UPDATE_TEST_REAL_FOLDER";
const AT: &str = "ALLMEDIA_UPDATE_TEST_REAL_AT";

const STEPS: [Step; 7] = [
    Step::Attached,
    Step::Checked,
    Step::Copied,
    Step::Detached,
    Step::CopyChecked,
    Step::Swapped,
    Step::PutAside,
];

/// Not a test of its own: the process that is cut off, for the next one.
#[test]
fn install_for_real_until_cut_off() {
    let (Some(folder), Ok(at)) = (env::var_os(FOLDER), env::var(AT)) else {
        return;
    };
    let mac = std::mem::ManuallyDrop::new(Mac(folder.into()));
    let tools = Arc::new(Cut(STEPS[at.parse::<usize>().unwrap()]));
    let plan = Install::plan_with(&mac.ready(), &mac.running(), tools);
    let _ = plan.unwrap().work();
}

/// The table of `tests.rs` once more, with images that are really attached
/// when the process ends.
#[test]
fn a_real_crash_at_any_step_leaves_a_whole_app() {
    let mac = RealMac::new("cut", |_| {});
    let (old, new) = (content(&mac.0.app()), content(&mac.0.theirs()));
    for (at, step) in STEPS.into_iter().enumerate() {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "install::real_tests::install_for_real_until_cut_off",
            ])
            .env(FOLDER, &mac.0.0)
            .env(AT, at.to_string())
            .output()
            .unwrap();
        let signal = std::os::unix::process::ExitStatusExt::signal(&output.status);
        assert_eq!(signal, Some(9), "{step:?}: {output:?}");
        let attached = matches!(step, Step::Attached | Step::Checked | Step::Copied);
        assert_eq!(mac.is_attached(), attached, "{step:?}");
        let swapped = matches!(step, Step::Swapped | Step::PutAside);
        let expected = if swapped { &new } else { &old };
        assert!(content(&mac.0.app()) == *expected, "{step:?}");

        tidy(&Real, &mac.0.updates(), &mac.0.place()).unwrap();
        assert!(!mac.is_attached(), "{step:?}");
        assert_eq!(names(&mac.0.updates()), [IMAGE], "{step:?}");
        assert_eq!(names(&mac.0.0.join("apps")), [APP], "{step:?}");
        assert!(content(&mac.0.app()) == *expected, "{step:?}");
        // The next step begins with the old one again.
        if step == Step::Swapped {
            fs::remove_dir_all(mac.0.app()).unwrap();
            make_app(&mac.0.app(), ID, "0.1.0", None);
            sign(&mac.0.app());
        }
    }
}

const MOVED: &str = "ALLMEDIA_UPDATE_TEST_MOVED_FOLDER";

/// Not a test of its own: the app that runs while it is moved, for the next
/// one.
#[test]
fn ask_after_being_moved() {
    let Some(folder) = env::var_os(MOVED) else {
        return;
    };
    let mac = std::mem::ManuallyDrop::new(Mac(folder.into()));
    fs::rename(mac.app(), mac.0.join("Moved.app")).unwrap();
    let running = Running::this("0.1.0".parse().unwrap()).unwrap();
    let error = Install::plan(&mac.ready(), &running).unwrap_err();
    assert!(
        matches!(&error, InstallError::Gone { app, old: None } if app.ends_with(APP)),
        "{error:?}"
    );
    println!("it knows that it was moved");
}

/// A program is told by the system where it was started, and not where it is
/// by now.
#[test]
fn a_real_app_that_is_moved_while_it_runs_says_so() {
    let mac = Mac::new("real-moved");
    let program = mac.app().join("Contents/MacOS/run");
    fs::copy(env::current_exe().unwrap(), &program).unwrap();
    let said = run(Command::new(&program)
        .args(["--exact", "install::real_tests::ask_after_being_moved"])
        .arg("--nocapture")
        .env(MOVED, &mac.0));
    assert!(said.contains("it knows that it was moved"), "{said}");
}
