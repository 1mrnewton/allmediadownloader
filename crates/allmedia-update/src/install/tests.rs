//! Installs with stand-ins for the programs of the system. The same with the
//! real ones is in `real_tests.rs`.

#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeMap,
    env,
    os::unix::fs::PermissionsExt,
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use super::{tools::Said, *};
use crate::{OsVersion, Package, Sha256, System};

pub(super) const ID: &str = "example.app";
/// No shell may see this name.
pub(super) const APP: &str = "An \"app\" of $(touch gone) 'n `x`; & more.app";

/// Where the process ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    After(Step),
    /// While the app is copied out of the image.
    InCopy,
}

/// An image is a folder whose content is copied to where it is attached, and
/// the signature of an app is a file in it: `whole` or `broken`, and the team.
#[derive(Default)]
struct StandIn {
    image: PathBuf,
    /// The disk can't exchange two names.
    old_disk: bool,
    cut: Option<Cut>,
    /// The copy is damaged on its way out of the image.
    bad_copy: bool,
    /// What `ditto` says when it fails in the middle.
    no_copy: Option<&'static str>,
    /// The first try to detach fails.
    in_use: AtomicBool,
    /// The version of macOS.
    os: Option<OsVersion>,
    /// What can't be deleted.
    stuck: Option<PathBuf>,
    /// What happens at a step, besides.
    at: Option<At>,
    /// What happens right before two names are exchanged, or before it turns
    /// out that the disk can't do that. Once.
    last_moment: Mutex<Option<Happens>>,
    /// The disk exchanges two names only so many times.
    exchanges: Option<AtomicUsize>,
    log: Mutex<Vec<Vec<OsString>>>,
}

type Happens = Box<dyn Fn() + Send + Sync>;
type At = (Step, Happens);

impl std::fmt::Debug for StandIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StandIn").finish_non_exhaustive()
    }
}

impl StandIn {
    fn said(code: i32, errors: &str) -> io::Result<Said> {
        Ok(Said {
            code: Some(code),
            errors: errors.to_owned(),
        })
    }

    fn note(&self, program: &Path, args: &[&OsStr]) {
        let mut line = vec![program.as_os_str().to_owned()];
        line.extend(args.iter().map(|&arg| arg.to_owned()));
        self.log.lock().unwrap().push(line);
    }

    /// The calls of `program`, without its name.
    fn calls(&self, program: &str) -> Vec<Vec<OsString>> {
        let log = self.log.lock().unwrap();
        let calls = log.iter().filter(|line| line[0] == program);
        calls.map(|line| line[1..].to_vec()).collect()
    }
}

impl Tools for StandIn {
    fn run(&self, program: &Path, args: &[&OsStr]) -> io::Result<Said> {
        self.note(program, args);
        let word = args[0].to_str().unwrap_or_default();
        let last = Path::new(args[args.len() - 1]);
        match (program.to_str().unwrap(), word) {
            (tools::HDIUTIL, "attach") => {
                assert!(Path::new(args[1]).is_file());
                for flag in ["-readonly", "-nobrowse"] {
                    assert!(args.contains(&OsStr::new(flag)));
                }
                copy_all(&self.image, last, || {})?;
                Self::said(0, "")
            }
            (tools::HDIUTIL, "detach") => {
                if self.in_use.swap(false, Ordering::SeqCst) {
                    return Self::said(16, "hdiutil: couldn't unmount - Resource busy");
                }
                let mount = Path::new(args[1]);
                fs::remove_dir_all(mount)?;
                fs::create_dir(mount)?;
                Self::said(0, "")
            }
            (tools::DITTO, _) => {
                copy_all(Path::new(args[0]), last, || {
                    if self.cut == Some(Cut::InCopy) {
                        end_here();
                    }
                })?;
                if let Some(said) = self.no_copy {
                    return Self::said(1, said);
                }
                if self.bad_copy {
                    fs::write(last.join("Contents/signature"), "broken not set")?;
                }
                Self::said(0, "")
            }
            (tools::CODESIGN, "--display") => {
                match fs::read_to_string(last.join("Contents/signature")) {
                    Ok(text) => {
                        let team = text.split_once(' ').unwrap().1;
                        Self::said(0, &format!("Identifier=x\nTeamIdentifier={team}\nA=b"))
                    }
                    Err(_) => Self::said(1, "x: code object is not signed at all"),
                }
            }
            (tools::CODESIGN, "--verify") => {
                assert!(args[1..].starts_with(&["--deep", "--strict"].map(OsStr::new)));
                let text = fs::read_to_string(last.join("Contents/signature"));
                let text = text.unwrap_or_default();
                let Some(("whole", team)) = text.split_once(' ') else {
                    return Self::said(1, "x: a sealed resource is missing or invalid\nIn: y");
                };
                let rule = args[3].to_str().and_then(|arg| arg.strip_prefix("-R="));
                match rule {
                    Some(rule) if !rule.ends_with(&format!("[subject.OU] = \"{team}\"")) => {
                        Self::said(3, "test-requirement: failed")
                    }
                    _ => Self::said(0, ""),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    fn start(&self, program: &Path, args: &[&OsStr], _: Stdio) -> io::Result<()> {
        self.note(program, args);
        Ok(())
    }

    fn exchange(&self, one: &Path, other: &Path) -> io::Result<()> {
        if let Some(happens) = self.last_moment.lock().unwrap().take() {
            happens();
        }
        if let Some(left) = &self.exchanges
            && left.fetch_sub(1, Ordering::SeqCst) == 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        match self.old_disk {
            true => Err(io::ErrorKind::Unsupported.into()),
            false => place::exchange(one, other),
        }
    }

    fn remove(&self, path: &Path) -> Result<(), Error> {
        match self.stuck.as_deref() == Some(path) {
            true => Err(failed(path)(io::ErrorKind::PermissionDenied.into())),
            false => place::remove(path),
        }
    }

    fn os_version(&self) -> Option<OsVersion> {
        self.os
    }

    fn reached(&self, step: Step) {
        if let Some((_, happens)) = self.at.as_ref().filter(|(at, _)| *at == step) {
            happens();
        }
        if self.cut == Some(Cut::After(step)) {
            end_here();
        }
    }
}

/// Ends the process with nothing tidied up. Not by `abort`, for which macOS
/// writes a crash report into the user's folder.
pub(super) fn end_here() -> ! {
    use rustix::process::{Signal, getpid, kill_process};

    let _ = kill_process(getpid(), Signal::KILL);
    unreachable!("the signal can't be refused")
}

fn copy_all(from: &Path, to: &Path, after_a_file: impl Fn() + Copy) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_all(&entry.path(), &to, after_a_file)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, to)?;
        } else {
            fs::copy(entry.path(), to)?;
            after_a_file();
        }
    }
    Ok(())
}

type Content = BTreeMap<PathBuf, Vec<u8>>;

/// Every file below a folder, with its content.
pub(super) fn content(folder: &Path) -> Content {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(content(&path).into_iter().map(|(name, bytes)| {
                let name = Path::new(path.file_name().unwrap()).join(name);
                (name, bytes)
            }));
        } else {
            let name = path.file_name().unwrap().into();
            found.insert(name, fs::read(&path).unwrap());
        }
    }
    found
}

/// The names in a folder, without those of locks.
pub(super) fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.filter(|name| !name.ends_with(".lock")).collect();
    names.sort();
    names
}

pub(super) fn make_app(path: &Path, id: &str, version: &str, signature: Option<&str>) {
    let contents = path.join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    let plist = format!(
        "<plist version=\"1.0\"><dict>
        <key>CFBundleExecutable</key><string>run</string>
        <key>CFBundleIdentifier</key><string>{id}</string>
        <key>CFBundleShortVersionString</key><string>{version}</string>
        </dict></plist>"
    );
    fs::write(contents.join("Info.plist"), plist).unwrap();
    fs::write(contents.join("MacOS/run"), format!("program {version}")).unwrap();
    if let Some(signature) = signature {
        fs::write(contents.join("signature"), signature).unwrap();
    }
}

/// Has an app ask for a version of macOS.
pub(super) fn needs_os(app: &Path, version: &str) {
    let list = app.join("Contents/Info.plist");
    let text = fs::read_to_string(&list).unwrap();
    let asks = format!("<key>LSMinimumSystemVersion</key><string>{version}</string>");
    fs::write(&list, text.replace("</dict>", &format!("{asks}</dict>"))).unwrap();
}

fn file_as_ready(path: &Path, version: &str) -> Ready {
    let (size, sha256) = Sha256::of_file(path).unwrap();
    Ready {
        path: path.to_owned(),
        version: version.parse().unwrap(),
        package: Package {
            url: "https://files.example/app".parse().unwrap(),
            size,
            sha256,
            min_os: None,
        },
    }
}

/// A folder with an app in version 0.1.0, an image with 0.2.0 and the folder
/// of the downloads. Gone after the test, except in the process that is cut
/// off.
pub(super) struct Mac(pub(super) PathBuf);

impl Mac {
    pub(super) fn new(name: &str) -> Self {
        let name = format!("allmedia-update-install-{name}-{}", std::process::id());
        // Beside the program of this test, in the folder cargo builds in.
        let folder = env::current_exe().unwrap().with_file_name(name);
        let _ = fs::remove_dir_all(&folder);
        for name in ["apps", "image", "updates"] {
            fs::create_dir_all(folder.join(name)).unwrap();
        }
        let mac = Self(folder);
        make_app(&mac.app(), ID, "0.1.0", Some("whole not set"));
        make_app(&mac.theirs(), ID, "0.2.0", Some("whole not set"));
        fs::write(mac.updates().join("update-0.2.0-x.dmg"), "an image").unwrap();
        mac
    }

    pub(super) fn app(&self) -> PathBuf {
        self.0.join("apps").join(APP)
    }

    /// What is replaced.
    pub(super) fn place(&self) -> Place {
        Place::Bundle(self.app())
    }

    pub(super) fn theirs(&self) -> PathBuf {
        self.0.join("image/New name.app")
    }

    pub(super) fn updates(&self) -> PathBuf {
        self.0.join("updates")
    }

    fn tools(&self) -> StandIn {
        StandIn {
            image: self.0.join("image"),
            ..StandIn::default()
        }
    }

    pub(super) fn ready(&self) -> Ready {
        file_as_ready(&self.updates().join("update-0.2.0-x.dmg"), "0.2.0")
    }

    pub(super) fn running(&self) -> Running {
        Running {
            version: "0.1.0".parse().unwrap(),
            system: Some(System::MacosAarch64),
            program: self.app().join("Contents/MacOS/run"),
            appimage: None,
            programs: None,
        }
    }

    fn install(&self, tools: StandIn) -> (Result<Installed, InstallError>, Arc<StandIn>) {
        let tools = Arc::new(tools);
        let plan = Install::plan_with(&self.ready(), &self.running(), tools.clone());
        (plan.and_then(Install::work), tools)
    }

    /// The old app is there as it was, and nothing else.
    pub(super) fn is_untouched(&self) {
        assert_eq!(names(&self.0.join("apps")), [APP]);
        assert_eq!(names(&self.updates()), ["update-0.2.0-x.dmg"]);
        let program = fs::read(self.app().join("Contents/MacOS/run")).unwrap();
        assert_eq!(program, b"program 0.1.0");
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        let _ = place::remove(&self.0);
    }
}

#[test]
fn an_app_is_replaced_by_the_one_in_the_image() {
    for old_disk in [false, true] {
        let mac = Mac::new(&format!("whole-{old_disk}"));
        let (old, new) = (content(&mac.app()), content(&mac.theirs()));
        let tools = StandIn {
            old_disk,
            in_use: true.into(),
            ..mac.tools()
        };
        let (installed, tools) = mac.install(tools);
        let installed = installed.unwrap();
        assert_eq!(content(&mac.app()), new);
        // Somebody looked into the image, so it took some force.
        let detach = tools.calls(tools::HDIUTIL).split_off(1);
        let mount = mac.updates().canonicalize().unwrap().join("mount");
        let mount = mount.into_os_string();
        let detaches: [Vec<OsString>; 2] = [
            vec!["detach".into(), mount.clone()],
            vec!["detach".into(), mount, "-force".into()],
        ];
        assert_eq!(detach, detaches);
        assert_eq!(names(&mac.updates()), ["update-0.2.0-x.dmg"]);

        // The version before stays until the new one has started.
        let aside = format!(".{APP}.update-old");
        assert_eq!(names(&mac.0.join("apps")), [aside.as_str(), APP]);
        assert_eq!(content(&mac.0.join("apps").join(aside)), old);
        tidy(&*tools, &mac.updates(), &mac.place()).unwrap();
        assert_eq!(names(&mac.0.join("apps")), [APP]);

        // The new one has its own name for the program; the path is ours.
        installed.start_again(["--quiet", "$(x)"]).unwrap();
        let program = mac.app().canonicalize().unwrap().join("Contents/MacOS/run");
        let started = tools.calls(program.to_str().unwrap());
        let wait = format!("--after-update={}", std::process::id());
        assert_eq!(started, [[wait.as_str(), "--quiet", "$(x)"]]);
    }
}

#[test]
fn what_is_not_the_next_version_of_this_app_is_refused() {
    type Change = fn(&Mac);
    type Expected = fn(&InstallError) -> bool;
    let cases: [(&str, Change, Expected); 9] = [
        (
            "other-id",
            |mac| make_app(&mac.theirs(), "example.other", "0.2.0", None),
            |e| matches!(e, InstallError::OtherApp(id) if id == "example.other"),
        ),
        (
            "lower",
            |mac| make_app(&mac.theirs(), ID, "0.0.9", None),
            |e| matches!(e, InstallError::NotNewer { found, .. } if found.to_string() == "0.0.9"),
        ),
        (
            "not-announced",
            |mac| make_app(&mac.theirs(), ID, "0.3.0", None),
            |e| matches!(e, InstallError::OtherVersion { found, .. } if found.to_string() == "0.3.0"),
        ),
        (
            "broken",
            |mac| make_app(&mac.theirs(), ID, "0.2.0", Some("broken not set")),
            |e| matches!(e, InstallError::BrokenSeal(said) if said.ends_with("invalid; In: y")),
        ),
        (
            "unsigned",
            |mac| fs::remove_file(mac.theirs().join("Contents/signature")).unwrap(),
            |e| matches!(e, InstallError::BrokenSeal(_)),
        ),
        (
            "two",
            |mac| make_app(&mac.0.join("image/Second.APP"), ID, "0.2.0", None),
            |e| matches!(e, InstallError::SeveralApps),
        ),
        (
            "none",
            |mac| {
                fs::remove_dir_all(mac.theirs()).unwrap();
                let link = mac.0.join("image/Link.app");
                std::os::unix::fs::symlink(mac.app(), link).unwrap();
            },
            |e| matches!(e, InstallError::NoApp),
        ),
        (
            "no-list",
            |mac| fs::write(mac.theirs().join("Contents/Info.plist"), "bplist00").unwrap(),
            |e| matches!(e, InstallError::UpdateUnreadable(_)),
        ),
        (
            "way-out",
            |mac| {
                let list = mac.theirs().join("Contents/Info.plist");
                let text = fs::read_to_string(&list).unwrap();
                fs::write(&list, text.replace(">run<", ">../../run<")).unwrap();
            },
            |e| matches!(e, InstallError::UpdateUnreadable(_)),
        ),
    ];
    for (name, change, expected) in cases {
        let mac = Mac::new(name);
        change(&mac);
        let (result, _) = mac.install(mac.tools());
        let error = result.unwrap_err();
        assert!(expected(&error), "{name}: {error:?}");
        assert!(!error.to_string().is_empty());
        mac.is_untouched();
    }
}

/// The user put a newer one there by hand, and an older one still runs.
#[test]
fn a_newer_app_at_the_place_stays() {
    let is_refused = |mac: &Mac, tools: StandIn| {
        let (result, tools) = mac.install(tools);
        let error = result.unwrap_err();
        let InstallError::NewerInstalled { found, installed } = &error else {
            panic!("{error:?}");
        };
        assert_eq!(
            [found, installed].map(ToString::to_string),
            ["0.2.0", "0.9.0"]
        );
        assert_eq!(names(&mac.0.join("apps")), [APP]);
        let program = fs::read(mac.app().join("Contents/MacOS/run")).unwrap();
        assert_eq!(program, b"program 0.9.0");
        tools
    };
    // Before the update came, and then nothing is copied either.
    let mac = Mac::new("newer-there");
    make_app(&mac.app(), ID, "0.9.0", Some("whole not set"));
    let tools = is_refused(&mac, mac.tools());
    assert!(tools.calls(tools::DITTO).is_empty());

    // While it is put in place.
    let mac = Mac::new("newer-comes");
    let app = mac.app();
    let comes = move || make_app(&app, ID, "0.9.0", Some("whole not set"));
    let tools = StandIn {
        at: Some((Step::Detached, Box::new(comes))),
        ..mac.tools()
    };
    is_refused(&mac, tools);

    // An app of somebody else is none of ours, whatever its version.
    let mac = Mac::new("foreign-comes");
    let (app, same) = (mac.app(), mac.0.join("same.app"));
    make_app(&same, "com.other.editor", "0.0.5", None);
    let foreign = content(&same);
    let comes = move || {
        fs::remove_dir_all(&app).unwrap();
        fs::rename(&same, &app).unwrap();
    };
    let tools = StandIn {
        at: Some((Step::CopyChecked, Box::new(comes))),
        ..mac.tools()
    };
    let error = mac.install(tools).0.unwrap_err();
    assert!(
        matches!(error, InstallError::Gone { old: None, .. }),
        "{error:?}"
    );
    assert_eq!(names(&mac.0.join("apps")), [APP]);
    assert!(content(&mac.app()) == foreign);

    // One between the two is replaced, and so is the same one: it can be a
    // test version, which has the number of its release.
    for version in ["0.1.5", "0.2.0"] {
        let mac = Mac::new(&format!("there-{version}"));
        make_app(&mac.app(), ID, version, Some("whole not set"));
        let _ = mac.install(mac.tools()).0.unwrap();
        assert!(content(&mac.app()) == content(&mac.theirs()));
    }
}

/// Ours was moved away while it runs. Nothing is known of it but its version
/// and its program.
#[test]
fn an_app_of_somebody_else_at_the_place_means_that_ours_is_gone() {
    // Newer than the update, older than what runs, between the two, the same
    // as the update, the same as what runs, and one of another kind.
    for version in ["3.0.0", "0.0.5", "0.1.5", "0.2.0", "0.1.0", "16.9"] {
        let mac = Mac::new(&format!("foreign-{version}"));
        fs::rename(mac.app(), mac.0.join("Moved.app")).unwrap();
        // Nor does it matter who signed it, even if that can't be told.
        let signature = Some("whole A\" or \"");
        make_app(&mac.app(), "com.other.editor", version, signature);
        if version == "0.1.0" {
            let programs = mac.app().join("Contents/MacOS");
            fs::rename(programs.join("run"), programs.join("edit")).unwrap();
            let list = mac.app().join("Contents/Info.plist");
            let text = fs::read_to_string(&list).unwrap();
            fs::write(&list, text.replace(">run<", ">edit<")).unwrap();
        }
        let foreign = content(&mac.app());
        let (result, tools) = mac.install(mac.tools());
        let error = result.unwrap_err();
        let place = mac.app().canonicalize().unwrap();
        assert!(
            matches!(&error, InstallError::Gone { app, old: None } if *app == place),
            "{version}: {error:?}"
        );
        assert!(tools.calls(tools::DITTO).is_empty(), "nothing was copied");
        assert_eq!(names(&mac.0.join("apps")), [APP]);
        assert_eq!(names(&mac.updates()), ["update-0.2.0-x.dmg"]);
        assert!(content(&mac.app()) == foreign);
    }
}

/// The manifest of these tests asks for no version.
#[test]
fn an_app_that_would_not_start_on_this_mac_is_refused() {
    let install = |name: &str, needs: &str, this: Option<&str>| {
        let mac = Mac::new(&format!("os-{name}"));
        needs_os(&mac.theirs(), needs);
        // That of the app that is there is nobody's business.
        needs_os(&mac.app(), "what?");
        let tools = StandIn {
            os: this.map(|this| this.parse().unwrap()),
            ..mac.tools()
        };
        let (result, tools) = mac.install(tools);
        if result.is_err() {
            mac.is_untouched();
            assert!(tools.calls(tools::DITTO).is_empty(), "nothing was copied");
        }
        result.map(drop)
    };
    for (name, needs, this) in [("same", "13.3", "13.3.0"), ("older", "11.0", "27.0.1")] {
        install(name, needs, Some(this)).unwrap();
    }
    for (name, needs, this) in [
        ("newer", "27.1", Some("27.0.1")),
        ("much-newer", "99.0", Some("27.0.1")),
        ("nobody-knows", "11.0", None),
    ] {
        let error = install(name, needs, this).unwrap_err();
        let said = error.to_string();
        let InstallError::NeedsOs { min, this: found } = error else {
            panic!("{name}: {error:?}");
        };
        assert_eq!(min, needs.parse().unwrap());
        assert_eq!(found, this.map(|this| this.parse().unwrap()));
        for version in [Some(needs), this].into_iter().flatten() {
            assert!(said.contains(&format!("macOS {version}")), "{said}");
        }
    }
    for (name, needs) in [("none", ""), ("words", "11.x"), ("space", "11.0 ")] {
        let error = install(name, needs, Some("27.0.1")).unwrap_err();
        assert!(
            matches!(&error, InstallError::UpdateUnreadable(said) if said.contains(&format!("{needs:?}"))),
            "{error:?}"
        );
        // Not where the image was.
        assert!(!error.to_string().contains('/'), "{error}");
    }
    // The app that is there is another matter: one can go and look.
    let mac = Mac::new("no-list-of-ours");
    fs::write(mac.app().join("Contents/Info.plist"), "bplist00").unwrap();
    let error = mac.install(mac.tools()).0.unwrap_err();
    let at = mac.app().canonicalize().unwrap();
    assert!(
        matches!(&error, InstallError::Unreadable(path) if *path == at),
        "{error:?}"
    );
}

#[test]
fn a_copy_that_was_damaged_on_the_way_is_not_used() {
    let mac = Mac::new("bad-copy");
    let tools = StandIn {
        bad_copy: true,
        ..mac.tools()
    };
    let error = mac.install(tools).0.unwrap_err();
    assert!(matches!(error, InstallError::BrokenSeal(_)), "{error:?}");
    mac.is_untouched();
}

/// Trying again helps with one of them only.
#[test]
fn a_full_disk_is_told_from_other_failures_of_the_copy() {
    let fails = |name: &str, said| {
        let mac = Mac::new(name);
        let tools = StandIn {
            no_copy: Some(said),
            ..mac.tools()
        };
        let error = mac.install(tools).0.unwrap_err();
        mac.is_untouched();
        error
    };
    let full = "ditto: /x/Contents/a: No space left on device\nditto: /x: No such file\n";
    let error = fails("full", full);
    assert!(
        matches!(&error, InstallError::Files(Error::Folder { source, .. })
            if source.kind() == io::ErrorKind::StorageFull),
        "{error:?}"
    );
    let error = fails("no-copy", "ditto: /x/Contents/a: Input/output error\n");
    assert!(matches!(error, InstallError::Tool { .. }), "{error:?}");
}

#[test]
fn a_test_version_has_the_number_of_its_release() {
    let mac = Mac::new("beta");
    let mut ready = mac.ready();
    ready.version = "0.2.0-beta.2".parse().unwrap();
    let mut running = mac.running();
    running.version = "0.2.0-beta.1".parse().unwrap();
    let plan = Install::plan_with(&ready, &running, Arc::new(mac.tools()));
    let _ = plan.unwrap().work().unwrap();
    let about = About::read(&mac.app()).unwrap();
    assert_eq!(about.version.to_string(), "0.2.0");
}

#[test]
fn a_signed_app_is_only_replaced_by_its_own_makers() {
    let signed = |name: &str, ours: &str, theirs: &str| {
        let mac = Mac::new(name);
        make_app(&mac.app(), ID, "0.1.0", Some(ours));
        make_app(&mac.theirs(), ID, "0.2.0", Some(theirs));
        let (result, tools) = mac.install(mac.tools());
        (result, tools.calls(tools::CODESIGN))
    };
    let (result, calls) = signed("same-team", "whole TEAM123456", "whole TEAM123456");
    let _ = result.unwrap();
    let rule = r#"-R=anchor apple generic and certificate leaf[subject.OU] = "TEAM123456""#;
    let verified = calls.iter().filter(|call| call[0] == "--verify");
    let rules: Vec<_> = verified.map(|call| call[3].clone()).collect();
    assert_eq!(rules, [rule, rule], "in the image, and in the copy");

    for (name, theirs) in [
        ("other-team", "whole TEAM999999"),
        ("no-team", "whole not set"),
    ] {
        let error = signed(name, "whole TEAM123456", theirs).0.unwrap_err();
        assert!(matches!(error, InstallError::OtherTeam), "{error:?}");
    }
    // The first version that is signed.
    let _ = signed("first-team", "whole not set", "whole TEAM123456")
        .0
        .unwrap();
    // A name that would end the text of the rule.
    let error = signed("bad-team", "whole A\" or \"", "whole not set").0;
    let error = error.unwrap_err();
    assert!(matches!(error, InstallError::Tool { .. }), "{error:?}");
}

#[test]
fn the_file_is_looked_at_again() {
    let mac = Mac::new("changed");
    let plan = || Install::plan_with(&mac.ready(), &mac.running(), Arc::new(mac.tools()));
    let (changed, gone, busy) = (plan().unwrap(), plan().unwrap(), plan().unwrap());

    let lock = Folder::new(mac.updates()).hold_downloads().unwrap();
    let error = busy.work().unwrap_err();
    assert!(
        matches!(error, InstallError::Files(Error::Busy)),
        "{error:?}"
    );
    drop(lock);

    let file = mac.updates().join("update-0.2.0-x.dmg");
    fs::write(&file, "an imagE").unwrap();
    let error = changed.work().unwrap_err();
    assert!(matches!(error, InstallError::Changed), "{error:?}");
    fs::remove_file(&file).unwrap();
    let error = gone.work().unwrap_err();
    assert!(matches!(error, InstallError::Changed), "{error:?}");
}

#[test]
fn a_plan_says_no_before_anything_is_done() {
    let mac = Mac::new("plan");
    let plan = |ready: &Ready, running: &Running| {
        let tools = Arc::new(mac.tools());
        let error = Install::plan_with(ready, running, tools.clone()).unwrap_err();
        assert!(tools.log.lock().unwrap().is_empty());
        error
    };
    // A place that can't be written to.
    let apps = mac.0.join("apps");
    let allow = |mode| fs::set_permissions(&apps, PermissionsExt::from_mode(mode)).unwrap();
    allow(0o555);
    let error = plan(&mac.ready(), &mac.running());
    allow(0o755);
    assert!(matches!(error, InstallError::NotWritable(_)), "{error:?}");

    // The version runs already.
    let mut running = mac.running();
    running.version = "0.2.0".parse().unwrap();
    let error = plan(&mac.ready(), &running);
    assert!(matches!(error, InstallError::NotNewer { .. }), "{error:?}");

    // The file is for another system.
    let mut ready = mac.ready();
    ready.path.set_extension("msi");
    let error = plan(&ready, &mac.running());
    assert!(
        matches!(error, InstallError::WrongSystem(Some(_))),
        "{error:?}"
    );

    // Not an installed app: a build from cargo, or a package.
    let mut running = mac.running();
    running.program = env::current_exe().unwrap();
    let error = plan(&mac.ready(), &running);
    assert!(matches!(error, InstallError::NotInstalled(_)), "{error:?}");
    running.system = Some(System::LinuxX86_64);
    let error = plan(&mac.ready(), &running);
    assert!(matches!(error, InstallError::NotInstalled(_)), "{error:?}");
    running.program = "/usr/lib/allmediadownloader/allmedia".into();
    let error = plan(&mac.ready(), &running);
    assert!(matches!(error, InstallError::PackageManager), "{error:?}");
    mac.is_untouched();
}

/// Has something happen to the folder of the app between the two renames.
fn between(mac: &Mac, happens: impl Fn(&Path) + Send + Sync + 'static) -> StandIn {
    let apps = mac.0.join("apps");
    StandIn {
        old_disk: true,
        at: Some((Step::Between, Box::new(move || happens(&apps)))),
        ..mac.tools()
    }
}

#[test]
fn an_app_that_can_not_be_swapped_is_put_back() {
    let mac = Mac::new("back");
    // There is no new one any more, so the second rename fails.
    let tools = between(&mac, |apps| {
        fs::remove_dir_all(apps.join(format!(".{APP}.update-new"))).unwrap();
    });
    let error = mac.install(tools).0.unwrap_err();
    assert!(
        matches!(error, InstallError::Files(Error::Folder { .. })),
        "{error:?}"
    );
    mac.is_untouched();
}

/// Somebody puts something at the place while nothing is there.
#[test]
fn what_somebody_puts_at_the_place_between_is_left_alone() {
    type Put = fn(&Path);
    fn link(to: &str, place: &Path) {
        std::os::unix::fs::symlink(to, place).unwrap();
    }
    let cases: [(&str, bool, Put); 9] = [
        ("app", true, |place| {
            make_app(place, ID, "0.9.0", Some("whole not set"));
        }),
        ("foreign-app", false, |place| {
            make_app(place, "com.other.editor", "3.0.0", Some("whole not set"));
        }),
        ("no-list", false, |place| {
            make_app(place, ID, "0.9.0", None);
            fs::write(place.join("Contents/Info.plist"), "bplist00").unwrap();
        }),
        // An AppImage is one, and that is no app on a Mac.
        ("file", false, |place| fs::write(place, "text").unwrap()),
        // A rename would take the place of this one.
        ("empty", false, |place| fs::create_dir(place).unwrap()),
        ("folder", false, |place| {
            fs::create_dir(place).unwrap();
            fs::write(place.join("letter"), "text").unwrap();
        }),
        ("link", false, |place| link("nowhere", place)),
        ("link-to-file", false, |place| link("../image.txt", place)),
        ("link-to-app", false, |place| {
            link("../image/New name.app", place)
        }),
    ];
    for (name, is_an_app, put) in cases {
        let mac = Mac::new(&format!("between-{name}"));
        fs::write(mac.0.join("image.txt"), "text").unwrap();
        let old = content(&mac.app());
        // The same once more, to compare with.
        fs::create_dir(mac.0.join("same")).unwrap();
        let same = mac.0.join("same").join(APP);
        put(&same);
        let is_as_it_was = || {
            let [there, same] = [mac.app(), same.clone()].map(|path| match path.read_link() {
                Ok(to) => (Some(to), None, Content::new()),
                Err(_) if path.is_file() => (None, fs::read(&path).ok(), Content::new()),
                Err(_) => (None, None, content(&path)),
            });
            assert!(there == same, "{name}");
        };
        let apps = mac.0.join("apps").canonicalize().unwrap();
        let hidden = format!(".{APP}.update-old");
        let is_taken = |error: InstallError| {
            let said = error.to_string();
            let InstallError::PlaceTaken {
                app,
                old: aside,
                is_app,
            } = error
            else {
                panic!("{name}: {error:?}");
            };
            assert_eq!([&app, &aside], [&apps.join(APP), &apps.join(&hidden)]);
            assert_eq!(is_app, is_an_app, "{name}");
            let expected = match is_an_app {
                true => "Another copy of",
                false => "Something else is at the app’s place",
            };
            assert!(said.contains(expected), "{said}");
            assert_eq!(said.contains(&hidden), !is_an_app, "{said}");
            is_as_it_was();
            assert_eq!(names(&apps), [&*hidden, APP], "{name}");
            assert!(content(&aside) == old, "{name}");
        };

        let tools = between(&mac, move |apps| put(&apps.join(APP)));
        is_taken(mac.install(tools).0.unwrap_err());
        if is_an_app {
            tidy(&mac.tools(), &mac.updates(), &mac.place()).unwrap();
            is_as_it_was();
            assert_eq!(names(&apps), [APP]);
            let again = mac.install(mac.tools()).0.unwrap_err();
            assert!(
                matches!(again, InstallError::NewerInstalled { .. }),
                "{again:?}"
            );
            continue;
        }
        // The old app is all there is, whatever is tried next.
        for _ in 0..2 {
            tidy(&mac.tools(), &mac.updates(), &mac.place()).unwrap();
            // Through that link it is the other app that would be replaced.
            if name != "link-to-app" {
                is_taken(mac.install(mac.tools()).0.unwrap_err());
            }
            is_as_it_was();
            assert!(content(&apps.join(&hidden)) == old, "{name}");
        }
        // As the sentence says.
        place::remove(&mac.app()).unwrap();
        fs::rename(apps.join(&hidden), mac.app()).unwrap();
        let _ = mac.install(mac.tools()).0.unwrap();
        assert!(content(&mac.app()) == content(&mac.theirs()), "{name}");
    }
}

/// An app with folders that may not be changed, and a link out of it.
#[test]
fn a_version_before_that_may_not_be_changed_is_deleted() {
    for old_disk in [false, true] {
        let mac = Mac::new(&format!("read-only-{old_disk}"));
        let outside = mac.0.join("outside");
        let deep = mac.app().join("Contents/Resources/deep");
        for folder in [&outside, &deep] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("file"), "text").unwrap();
        }
        std::os::unix::fs::symlink(&outside, deep.join("link")).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let allow =
            |path: &Path, mode| fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
        for folder in [&*deep, deep.parent().unwrap(), &mac.app(), &outside] {
            allow(folder, 0o555);
        }

        let tools = StandIn {
            old_disk,
            ..mac.tools()
        };
        let (installed, tools) = mac.install(tools);
        let _ = installed.unwrap();
        assert!(content(&mac.app()) == content(&mac.theirs()));
        let aside = format!(".{APP}.update-old");
        assert_eq!(names(&mac.0.join("apps")), [aside.as_str(), APP]);

        tidy(&*tools, &mac.updates(), &mac.place()).unwrap();
        assert_eq!(names(&mac.0.join("apps")), [APP]);
        // Where the link led, nothing happened.
        assert_eq!(
            (mode(&outside), names(&outside)),
            (0o555, vec!["file".to_owned()])
        );
        allow(&outside, 0o755);
    }
}

#[test]
fn what_can_not_be_deleted_is_in_nobodys_way() {
    for old_disk in [false, true] {
        for end in ["old", "new"] {
            let mac = Mac::new(&format!("stuck-{end}-{old_disk}"));
            let old = content(&mac.app());
            let apps = mac.0.join("apps");
            let stuck = format!(".{APP}.update-{end}");
            make_app(&apps.join(&stuck), ID, "0.0.9", None);
            // As `carry_out` finds the app.
            let stuck_at = apps.canonicalize().unwrap().join(&stuck);
            let tools = StandIn {
                old_disk,
                stuck: Some(stuck_at.clone()),
                ..mac.tools()
            };
            let (installed, tools) = mac.install(tools);
            let _ = installed.unwrap();
            assert!(content(&mac.app()) == content(&mac.theirs()));
            let aside = match end {
                "old" => format!(".{APP}.update-old-2"),
                _ => format!(".{APP}.update-old"),
            };
            assert!(content(&apps.join(&aside)) == old);

            // The next start says what stays, and removes the rest.
            let app = mac.app().canonicalize().unwrap();
            let error = tidy(&*tools, &mac.updates(), &Place::Bundle(app.clone())).unwrap_err();
            assert!(
                matches!(&error, Error::Folder { path, .. } if *path == stuck_at),
                "{error:?}"
            );
            assert_eq!(names(&apps), [&*stuck, APP]);
            tidy(&Real, &mac.updates(), &Place::Bundle(app.clone())).unwrap();
            assert_eq!(names(&apps), [APP]);
        }
    }
}

/// Neither the new one can be put in its place nor the old one back.
#[test]
fn an_app_that_can_not_be_put_back_is_not_lost() {
    let mac = Mac::new("not-back");
    let (old, new) = (content(&mac.app()), content(&mac.theirs()));
    let allow = |apps: &Path, mode| fs::set_permissions(apps, PermissionsExt::from_mode(mode));
    let tools = between(&mac, move |apps| allow(apps, 0o555).unwrap());
    let error = mac.install(tools).0.unwrap_err();
    allow(&mac.0.join("apps"), 0o755).unwrap();

    let apps = mac.0.join("apps").canonicalize().unwrap();
    let aside = apps.join(format!(".{APP}.update-old"));
    assert!(
        error.to_string().contains(aside.to_str().unwrap()),
        "{error}"
    );
    let InstallError::NotPutBack {
        app,
        old: at,
        new: copy,
        ..
    } = error
    else {
        panic!("{error:?}");
    };
    assert_eq!([app, at], [apps.join(APP), aside]);
    assert_eq!(copy, apps.join(format!(".{APP}.update-new")));
    both_are_beside_the_place(&mac, &old, &new);
}

/// A hidden copy that could not be deleted long ago can have a higher number
/// than the one that runs, which took the first name that was free. To bring
/// that one back would be a step back.
#[test]
fn of_several_hidden_copies_only_the_one_that_runs_is_named() {
    let mac = Mac::new("several");
    let apps = mac.0.join("apps");
    let hidden = |end: &str| apps.join(format!(".{APP}.update-old{end}"));
    let named = |running: &str| {
        let mut app = mac.running();
        app.version = running.parse().unwrap();
        let plan = Install::plan_with(&mac.ready(), &app, Arc::new(mac.tools()));
        let error = plan.unwrap_err();
        let said = error.to_string();
        let old = match error {
            InstallError::Gone { old, .. } => old,
            InstallError::PlaceTaken { old, .. } => Some(old),
            error => panic!("{error:?}"),
        };
        assert_eq!(said.contains("ename"), old.is_some(), "{said}");
        old
    };
    fs::rename(mac.app(), hidden("")).unwrap();
    make_app(&hidden("-2"), ID, "0.0.1", None);
    make_app(&hidden("-3"), ID, "0.1.5", None);
    make_app(&hidden("-4"), ID, "0.1.2", None);
    for taken in ["by nothing", "by a file", "by a folder", "by an app"] {
        let _ = place::remove(&mac.app());
        match taken {
            "by a file" => fs::write(mac.app(), "text").unwrap(),
            "by a folder" => fs::create_dir(mac.app()).unwrap(),
            "by an app" => make_app(&mac.app(), "com.other.editor", "0.1.1", None),
            _ => {}
        }
        assert_eq!(named("0.1.0"), Some(hidden("")));
        // Its list can't say that it is a test version.
        assert_eq!(named("0.1.0-beta.1"), Some(hidden("")));
        assert_eq!(named("0.0.1"), Some(hidden("-2")));
        assert_eq!(named("0.1.1"), None, "{taken}");
    }
}

/// An AppImage in version 0.1.0, and the file of 0.2.0.
struct Linux(Mac);

impl Linux {
    const NAME: &str = "All 'my' $(touch gone) \"media\".AppImage";

    fn new(name: &str) -> Self {
        let linux = Self(Mac::new(name));
        fs::remove_dir_all(linux.0.app()).unwrap();
        fs::write(linux.app(), "program 0.1.0").unwrap();
        let mode = PermissionsExt::from_mode(0o755);
        fs::set_permissions(linux.app(), mode).unwrap();
        fs::remove_file(linux.0.updates().join("update-0.2.0-x.dmg")).unwrap();
        fs::write(linux.file(), "program 0.2.0").unwrap();
        let mode = PermissionsExt::from_mode(0o600);
        fs::set_permissions(linux.file(), mode).unwrap();
        linux
    }

    fn app(&self) -> PathBuf {
        self.0.0.join("apps").join(Self::NAME)
    }

    fn file(&self) -> PathBuf {
        self.0.updates().join("update-0.2.0-x.AppImage")
    }

    /// As if the program ran from a mounted AppImage, `file`.
    fn running(&self, file: &Path) -> Running {
        Running {
            version: "0.1.0".parse().unwrap(),
            system: Some(System::LinuxX86_64),
            program: "/tmp/.mount_All/usr/lib/allmedia".into(),
            appimage: Some(AppImage {
                file: file.to_owned(),
                folder: "/tmp/.mount_All".into(),
            }),
            programs: None,
        }
    }

    fn plan(&self, running: &Running, tools: StandIn) -> Result<Install, InstallError> {
        let ready = file_as_ready(&self.file(), "0.2.0");
        Install::plan_with(&ready, running, Arc::new(tools))
    }
}

#[test]
fn an_appimage_is_replaced_and_can_be_run() {
    let linux = Linux::new("appimage");
    let app = linux.app();
    let plan = linux.plan(&linux.running(&app), StandIn::default());
    let plan = plan.unwrap();
    assert_eq!(plan.replaces(), Some(&*app));
    let installed = plan.work().unwrap();
    assert_eq!(fs::read(&app).unwrap(), b"program 0.2.0");
    let mode = fs::metadata(&app).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(names(&linux.0.0.join("apps")), [Linux::NAME]);
    assert_eq!(installed.program, Some(app));
}

#[test]
fn an_appimage_that_is_not_ours_is_left_alone() {
    let linux = Linux::new("not-ours");
    let link = linux.0.0.join("apps/Link.AppImage");
    std::os::unix::fs::symlink(linux.app(), &link).unwrap();
    // A file that every Unix has, and that belongs to root.
    let foreign = Path::new("/etc/hosts").canonicalize().unwrap();
    let folder = linux.0.0.join("apps");
    let relative = Path::new("All.AppImage");
    for file in [&*link, &foreign, &folder, relative] {
        let error = linux.plan(&linux.running(file), StandIn::default());
        let error = error.unwrap_err();
        assert!(
            matches!(&error, InstallError::NotOurs(path) if path == file),
            "{error:?}"
        );
    }

    let allow = |mode| fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
    allow(0o555);
    let error = linux.plan(&linux.running(&linux.app()), StandIn::default());
    allow(0o755);
    let error = error.unwrap_err();
    assert!(matches!(error, InstallError::NotWritable(_)), "{error:?}");
    assert_eq!(fs::read(linux.app()).unwrap(), b"program 0.1.0");
}

/// Before the plan, after it, and while the new one is made.
#[test]
fn an_app_that_was_moved_while_it_runs_has_a_reason_of_its_own() {
    let is_gone = |error: InstallError, place: &Path| {
        let said = error.to_string();
        assert!(
            matches!(&error, InstallError::Gone { app, old: None } if app == place),
            "{error:?}"
        );
        assert!(said.contains("no longer at its place"), "{said}");
    };
    // Before the plan, or between it and the work.
    for planned in [false, true] {
        let mac = Mac::new(&format!("moved-{planned}"));
        let old = content(&mac.app());
        let moved = mac.0.join("Moved.app");
        let tools = Arc::new(mac.tools());
        let plan = || Install::plan_with(&mac.ready(), &mac.running(), tools.clone());
        let early = planned.then(|| plan().unwrap());
        let place = match &early {
            // By now there are no links in it.
            Some(plan) => plan.replaces().unwrap().to_owned(),
            None => mac.app(),
        };
        fs::rename(mac.app(), &moved).unwrap();
        let error = match early {
            Some(plan) => plan.work().unwrap_err(),
            None => plan().unwrap_err(),
        };
        is_gone(error, &place);
        assert!(tools.log.lock().unwrap().is_empty());
        assert_eq!(names(&mac.0.join("apps")), [""; 0]);
        assert!(content(&moved) == old);
    }

    // While the new one is made, and with the folder it was in.
    for (with_folder, old_disk, step) in [
        (false, false, Step::Attached),
        (false, false, Step::CopyChecked),
        (false, true, Step::CopyChecked),
        (true, false, Step::CopyChecked),
        (true, true, Step::CopyChecked),
    ] {
        let name = format!("moved-late-{with_folder}-{old_disk}-{step:?}");
        let mac = Mac::new(&name);
        let old = content(&mac.app());
        let place = mac.app().canonicalize().unwrap();
        let moved = mac.0.join("moved");
        let (from, to) = match with_folder {
            true => (mac.0.join("apps"), moved.clone()),
            false => (mac.app(), moved.join(APP)),
        };
        let moves = move || {
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(&from, &to).unwrap();
        };
        let tools = StandIn {
            old_disk,
            at: Some((step, Box::new(moves))),
            ..mac.tools()
        };
        is_gone(mac.install(tools).0.unwrap_err(), &place);
        assert!(content(&moved.join(APP)) == old);
        if !with_folder {
            assert_eq!(names(&mac.0.join("apps")), [""; 0]);
        }
    }

    let linux = Linux::new("moved-appimage");
    let app = linux.app();
    let moved = linux.0.0.join("Moved.AppImage");
    let (from, to) = (app.clone(), moved.clone());
    let tools = StandIn {
        at: Some((
            Step::Copied,
            Box::new(move || fs::rename(&from, &to).unwrap()),
        )),
        ..StandIn::default()
    };
    let plan = linux.plan(&linux.running(&app), tools).unwrap();
    is_gone(plan.work().unwrap_err(), &app);
    assert_eq!(names(&linux.0.0.join("apps")), [""; 0]);
    assert_eq!(fs::read(&moved).unwrap(), b"program 0.1.0");
    let error = linux.plan(&linux.running(&app), StandIn::default());
    is_gone(error.unwrap_err(), &app);
}

/// The link is still there, and leads nowhere.
#[test]
fn an_app_that_was_started_through_a_link_and_moved_is_gone_too() {
    for relative in [false, true] {
        let mac = Mac::new(&format!("moved-link-{relative}"));
        let link = mac.0.join("Link.app");
        let to = match relative {
            true => Path::new("apps").join(APP),
            false => mac.app(),
        };
        std::os::unix::fs::symlink(to, &link).unwrap();
        let mut running = mac.running();
        running.program = link.join("Contents/MacOS/run");
        let plan = || Install::plan_with(&mac.ready(), &running, Arc::new(mac.tools()));
        let replaces = plan().unwrap().replaces().unwrap().to_owned();
        assert_eq!(replaces, mac.app().canonicalize().unwrap());

        // First it is moved, and then it is where an install leaves it.
        let hidden = mac.0.join("apps").join(format!(".{APP}.update-old"));
        for (to, copy) in [
            (mac.0.join("Moved.app"), None),
            (hidden.clone(), Some(&hidden)),
        ] {
            fs::rename(mac.app(), &to).unwrap();
            let error = plan().unwrap_err();
            assert!(
                matches!(&error, InstallError::Gone { app, old }
                    if *app == mac.app() && old.as_ref() == copy),
                "{error:?}"
            );
            assert!(link.is_symlink());
            fs::rename(&to, mac.app()).unwrap();
        }
    }
    // A file is there now, and no copy beside it.
    let mac = Mac::new("moved-file");
    fs::remove_dir_all(mac.app()).unwrap();
    fs::write(mac.app(), "text").unwrap();
    let plan = Install::plan_with(&mac.ready(), &mac.running(), Arc::new(mac.tools()));
    let error = plan.unwrap_err();
    assert!(
        matches!(error, InstallError::Gone { old: None, .. }),
        "{error:?}"
    );
    assert_eq!(fs::read(mac.app()).unwrap(), b"text");
}

/// Has an app come to the place at the last moment, after everything was
/// checked. Ours is moved away from there.
fn at_the_last_moment(mac: &Mac, id: &str, version: &str) -> (Content, StandIn) {
    let (place, moved) = (mac.app(), mac.0.join("Moved.app"));
    let other = mac.0.join("other.app");
    make_app(&other, id, version, Some("whole not set"));
    let comes = content(&other);
    let happens: Happens = Box::new(move || {
        fs::rename(&place, &moved).unwrap();
        fs::rename(&other, &place).unwrap();
    });
    let tools = StandIn {
        last_moment: Mutex::new(Some(happens)),
        ..mac.tools()
    };
    (comes, tools)
}

#[test]
fn what_comes_to_the_place_at_the_last_moment_is_put_back() {
    for old_disk in [false, true] {
        let mac = Mac::new(&format!("last-moment-{old_disk}"));
        let ours = content(&mac.app());
        let (foreign, tools) = at_the_last_moment(&mac, "com.other.editor", "3.0.0");
        let (result, _) = mac.install(StandIn { old_disk, ..tools });
        let place = mac.app().canonicalize().unwrap();
        let is_gone = |error: &InstallError| {
            assert!(
                matches!(error, InstallError::Gone { app, old: None } if *app == place),
                "{error:?}"
            );
            assert_eq!(names(&mac.0.join("apps")), [APP]);
            assert!(content(&mac.app()) == foreign);
        };
        is_gone(&result.unwrap_err());
        // Nothing is in the way of the next try, nor is that app replaced.
        let plan = Install::plan_with(&mac.ready(), &mac.running(), Arc::new(mac.tools()));
        is_gone(&plan.unwrap().work().unwrap_err());
        place::remove(&mac.app()).unwrap();
        fs::rename(mac.0.join("Moved.app"), mac.app()).unwrap();
        assert!(content(&mac.app()) == ours);
        let _ = mac.install(mac.tools()).0.unwrap();
        assert!(content(&mac.app()) == content(&mac.theirs()));

        // One of ours that is newer than the update is not lost either.
        let mac = Mac::new(&format!("last-moment-newer-{old_disk}"));
        let (newer, tools) = at_the_last_moment(&mac, ID, "0.9.0");
        let error = mac.install(StandIn { old_disk, ..tools }).0.unwrap_err();
        assert!(
            matches!(error, InstallError::NewerInstalled { .. }),
            "{error:?}"
        );
        assert_eq!(names(&mac.0.join("apps")), [APP]);
        assert!(content(&mac.app()) == newer);

        // Nor is a file.
        let mac = Mac::new(&format!("last-moment-file-{old_disk}"));
        let (place, moved) = (mac.app(), mac.0.join("Moved.app"));
        let happens: Happens = Box::new(move || {
            fs::rename(&place, &moved).unwrap();
            fs::write(&place, "text").unwrap();
        });
        let tools = StandIn {
            old_disk,
            last_moment: Mutex::new(Some(happens)),
            ..mac.tools()
        };
        let error = mac.install(tools).0.unwrap_err();
        assert!(matches!(error, InstallError::Gone { .. }), "{error:?}");
        assert_eq!(names(&mac.0.join("apps")), [APP]);
        assert_eq!(fs::read(mac.app()).unwrap(), b"text");
    }
}

/// The names were exchanged once, and then the disk does not do it again.
#[test]
fn what_can_not_be_put_back_at_the_last_moment_is_not_lost() {
    let mac = Mac::new("last-moment-stays");
    let (foreign, tools) = at_the_last_moment(&mac, "com.other.editor", "3.0.0");
    let tools = StandIn {
        exchanges: Some(1.into()),
        ..tools
    };
    let error = mac.install(tools).0.unwrap_err();
    let apps = mac.0.join("apps").canonicalize().unwrap();
    let hidden = format!(".{APP}.update-old");
    assert!(
        matches!(&error, InstallError::NotPutBack { app, old, new, .. }
            if *app == apps.join(APP) && new == app && *old == apps.join(&hidden)),
        "{error:?}"
    );
    for _ in 0..2 {
        assert_eq!(names(&apps), [&*hidden, APP]);
        assert!(content(&apps.join(&hidden)) == foreign);
        assert!(content(&mac.app()) == content(&mac.theirs()));
        tidy(&mac.tools(), &mac.updates(), &mac.place()).unwrap();
    }
}

/// Each link leads to the one before, and the first one to the app.
#[test]
fn links_to_links_are_followed_to_their_end() {
    let mac = Mac::new("links");
    let at = |number: usize| mac.0.join(format!("links/{number}/Link.app"));
    let link = |to: &Path, at: &Path| {
        let _ = fs::remove_file(at);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(to, at).unwrap();
    };
    let plan = |link: &Path| {
        let mut running = mac.running();
        running.program = link.join("Contents/MacOS/run");
        Install::plan_with(&mac.ready(), &running, Arc::new(mac.tools()))
    };
    let is_gone = |link: &Path, place: &Path, copy: Option<&Path>| {
        let error = plan(link).unwrap_err();
        assert!(
            matches!(&error, InstallError::Gone { app, old }
                if app == place && old.as_deref() == copy),
            "{error:?}"
        );
    };
    link(&mac.app(), &at(1));
    for number in 2..=17 {
        let before = match number % 2 {
            0 => Path::new("..").join(format!("{}/Link.app", number - 1)),
            _ => at(number - 1),
        };
        link(&before, &at(number));
    }
    let place = mac.app().canonicalize().unwrap();
    assert_eq!(plan(&at(3)).unwrap().replaces(), Some(&*place));

    // First it is moved, and then it is where an install leaves it.
    let hidden = mac.0.join("apps").join(format!(".{APP}.update-old"));
    let moved = mac.0.join("Moved.app");
    for (to, copy) in [(&moved, None), (&hidden, Some(&*hidden))] {
        fs::rename(mac.app(), to).unwrap();
        for number in [1, 2, 3, 16] {
            is_gone(&at(number), &mac.app(), copy);
        }
        // More than anybody has.
        is_gone(&at(17), &at(17), None);
        fs::rename(to, mac.app()).unwrap();
    }

    // Somebody put a link at the place, which is not the end then.
    fs::rename(mac.app(), &hidden).unwrap();
    link(Path::new("nowhere"), &mac.app());
    let error = plan(&at(2)).unwrap_err();
    assert!(
        matches!(&error, InstallError::PlaceTaken { app, old, is_app: false }
            if *app == mac.app() && *old == hidden),
        "{error:?}"
    );

    // In a circle, of several and of one.
    link(&at(3), &at(1));
    is_gone(&at(2), &at(2), None);
    link(&at(1), &at(1));
    is_gone(&at(1), &at(1), None);
}

/// As far as it goes without Windows: the command line.
#[test]
fn on_windows_the_installer_is_started() {
    let mac = Mac::new("windows");
    let file = mac.updates().join("update 0.2.0 $(x).msi");
    fs::write(&file, "an installer").unwrap();
    let running = Running {
        version: "0.1.0".parse().unwrap(),
        system: Some(System::WindowsX86_64),
        program: mac.0.join("apps/App/allmedia.exe"),
        appimage: None,
        programs: Some(mac.0.join("apps")),
    };
    let tools = Arc::new(StandIn::default());
    let ready = file_as_ready(&file, "0.2.0");
    let plan = Install::plan_with(&ready, &running, tools.clone()).unwrap();
    assert_eq!(plan.replaces(), None);
    let installed = plan.work().unwrap();
    installed.start_again([""; 0]).unwrap();

    let log = tools.log.lock().unwrap().clone();
    let program = Path::new(r"C:\Windows")
        .join("System32")
        .join("msiexec.exe");
    let expected = [program.into_os_string(), "/i".into(), file.into_os_string()];
    assert_eq!(log, [expected]);
}

const CUT_FOLDER: &str = "ALLMEDIA_UPDATE_TEST_CUT_FOLDER";
const CUT_AT: &str = "ALLMEDIA_UPDATE_TEST_CUT_AT";

const CUTS: [Cut; 9] = [
    Cut::After(Step::Attached),
    Cut::After(Step::Checked),
    Cut::InCopy,
    Cut::After(Step::Copied),
    Cut::After(Step::Detached),
    Cut::After(Step::CopyChecked),
    BETWEEN,
    Cut::After(Step::Swapped),
    Cut::After(Step::PutAside),
];

/// Only on a disk that can't exchange two names.
const BETWEEN: Cut = Cut::After(Step::Between);

/// Not a test of its own: the process that is cut off, for the next one.
#[test]
fn install_until_cut_off() {
    let (Some(folder), Ok(at)) = (env::var_os(CUT_FOLDER), env::var(CUT_AT)) else {
        return;
    };
    let (kind, at) = at.split_once(' ').unwrap();
    // Not dropped, whatever happens: the folder is the other process's.
    let mac = std::mem::ManuallyDrop::new(Mac(folder.into()));
    let tools = StandIn {
        cut: Some(CUTS[at.parse::<usize>().unwrap()]),
        old_disk: kind == "old-disk",
        ..mac.tools()
    };
    if kind == "appimage" {
        let linux = std::mem::ManuallyDrop::new(Linux(Mac(mac.0.clone())));
        let plan = linux.plan(&linux.running(&linux.app()), tools);
        let _ = plan.unwrap().work();
    } else {
        let _ = mac.install(tools);
    }
    println!("not cut off");
}

/// Ends another process at a point of its install, as a crash would.
fn cut_off(folder: &Path, kind: &str, at: usize) {
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "install::tests::install_until_cut_off"])
        .arg("--nocapture")
        .env(CUT_FOLDER, folder)
        .env(CUT_AT, format!("{kind} {at}"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    let signal = std::os::unix::process::ExitStatusExt::signal(&output.status);
    assert_eq!(signal, Some(9), "{kind} {:?}: {said}", CUTS[at]);
    assert!(!said.contains("not cut off"), "{kind} {:?}", CUTS[at]);
}

#[test]
fn a_crash_at_any_step_leaves_a_whole_app() {
    for kind in ["new-disk", "old-disk"] {
        for (at, cut) in CUTS.into_iter().enumerate() {
            if cut == BETWEEN && kind == "new-disk" {
                continue;
            }
            let mac = Mac::new(&format!("cut-{kind}-{at}"));
            let (old, new) = (content(&mac.app()), content(&mac.theirs()));
            cut_off(&mac.0, kind, at);
            if cut == BETWEEN {
                both_are_beside_the_place(&mac, &old, &new);
                continue;
            }
            let swapped = matches!(cut, Cut::After(Step::Swapped | Step::PutAside));
            let expected = if swapped { &new } else { &old };
            assert!(content(&mac.app()) == *expected, "{kind} {cut:?}");

            // The next start.
            let tools = mac.tools();
            tidy(&tools, &mac.updates(), &mac.place()).unwrap();
            assert_eq!(names(&mac.0.join("apps")), [APP], "{kind} {cut:?}");
            let left = names(&mac.updates());
            assert_eq!(left, ["update-0.2.0-x.dmg"], "{kind} {cut:?}");
            assert!(content(&mac.app()) == *expected, "{kind} {cut:?}");
        }
    }
}

/// The one moment without an app at its place. Nothing of the two is deleted
/// then, whatever is done next.
fn both_are_beside_the_place(mac: &Mac, old: &Content, new: &Content) {
    let whole = || {
        let apps = mac.0.join("apps");
        let [aside, copy] = ["old", "new"].map(|end| format!(".{APP}.update-{end}"));
        assert_eq!(names(&apps), [copy.as_str(), &aside]);
        assert!(content(&apps.join(aside)) == *old);
        assert!(content(&apps.join(copy)) == *new);
    };
    whole();
    tidy(&mac.tools(), &mac.updates(), &mac.place()).unwrap();
    whole();
    // The one that still runs is asked again, and says where it is.
    let error = mac.install(mac.tools()).0.unwrap_err();
    let apps = mac.0.join("apps");
    let aside = apps.join(format!(".{APP}.update-old"));
    assert!(
        matches!(&error, InstallError::Gone { app, old }
            if *app == mac.app() && old.as_ref() == Some(&aside)),
        "{error:?}"
    );
    assert!(error.to_string().contains(aside.to_str().unwrap()));
    whole();
}

/// Without a start in between, too: the user asks again.
#[test]
fn an_install_goes_through_after_one_that_was_cut_off() {
    for (at, cut) in CUTS.into_iter().enumerate() {
        if cut == BETWEEN {
            continue;
        }
        let mac = Mac::new(&format!("again-{at}"));
        let new = content(&mac.theirs());
        cut_off(&mac.0, "new-disk", at);
        let (installed, _) = mac.install(mac.tools());
        let _ = installed.unwrap_or_else(|e| panic!("{cut:?}: {e}"));
        assert!(content(&mac.app()) == new, "{cut:?}");
    }
}

#[test]
fn a_crash_at_any_step_leaves_a_whole_appimage() {
    for (at, cut) in CUTS.into_iter().enumerate() {
        let Cut::After(step @ (Step::Copied | Step::CopyChecked | Step::Swapped)) = cut else {
            continue;
        };
        let linux = Linux::new(&format!("cut-appimage-{at}"));
        cut_off(&linux.0.0, "appimage", at);
        let version = if step == Step::Swapped { "0.2" } else { "0.1" };
        let expected = format!("program {version}.0");
        assert_eq!(fs::read_to_string(linux.app()).unwrap(), expected);
        tidy(
            &StandIn::default(),
            &linux.0.updates(),
            &Place::AppImage(linux.app()),
        )
        .unwrap();
        assert_eq!(names(&linux.0.0.join("apps")), [Linux::NAME], "{cut:?}");
        assert_eq!(fs::read_to_string(linux.app()).unwrap(), expected);
    }
}
