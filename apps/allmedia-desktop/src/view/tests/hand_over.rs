//! The login of a site, from what the extension writes to the question in the
//! window and a download that needs it: through the real native host and a real
//! socket. No browser takes part, and all cookies are made up.

use std::{
    env,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::OnceLock,
};

use allmedia_core::CookieSource;
use serde_json::{Value, json};

use super::{logins::Members, *};
use crate::{
    cookies::{
        tests::SECRET,
        words::{ASKING, ONE_AT_A_TIME},
    },
    instance::Reception,
};

/// What the extension writes for a page of www.example.com, letter for letter.
const FROM_EXTENSION: &str =
    include_str!("../../../../allmedia-native-host/tests/cookies-from-extension.json");

/// Names the native host to a test that runs in a process of its own.
pub(super) const HOST: &str = "ALLMEDIA_DESKTOP_TEST_HOST";

/// The native host as it is now. Cargo builds it for its own tests only.
///
/// It is built once for all: each build takes the program away for a moment and
/// puts it back, new or not, and nobody can start it in between. So a test that
/// starts another process builds it before, and tells that process with `HOST`.
pub(super) fn host() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        if let Some(built) = env::var_os(HOST) {
            return built.into();
        }
        let built = Command::new(env!("CARGO"))
            .args(["build", "--package", "allmedia-native-host"])
            .args(["--message-format", "json"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(built.status.success(), "the native host does not build");
        let lines = built.stdout.split(|byte| *byte == b'\n');
        let mut made = lines.filter_map(|line| serde_json::from_slice::<Value>(line).ok());
        let program = made.find_map(|made| {
            let is_host = made["target"]["name"] == "allmedia-native-host";
            Some(made["executable"].as_str().filter(|_| is_host)?.to_owned())
        });
        program.unwrap().into()
    })
}

/// Gives the host one message as a browser does. Its answer. Only the add-on
/// for Firefox does not say which browser it is in, and Firefox starts the
/// host with other arguments.
fn through_the_host(data: &Path, message: &str) -> Value {
    let named = message.contains(r#""from":"#);
    let arguments: &[&str] = match named {
        true => &["chrome-extension://abcdefghijklmnopabcdefghijklmnop/"],
        false => &["/app.allmedia.host.json", "allmedia@1mrnewton.github.io"],
    };
    let mut child = Command::new(host())
        .args(arguments)
        .env("ALLMEDIA_DATA_DIR", data)
        // It must not start the app of this computer, whatever happens.
        .env("ALLMEDIA_APP", data.join("no-such-app"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let length = u32::try_from(message.len()).unwrap();
    input.write_all(&length.to_ne_bytes()).unwrap();
    input.write_all(message.as_bytes()).unwrap();
    let mut output = child.stdout.take().unwrap();
    let mut length = [0; 4];
    output.read_exact(&mut length).unwrap();
    let mut answer = vec![0; u32::from_ne_bytes(length) as usize];
    output.read_exact(&mut answer).unwrap();
    // The browser closes it once it has the answer.
    drop(input);
    let mut log = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    assert!(child.wait().unwrap().success(), "{log}");
    let answer = String::from_utf8(answer).unwrap();
    assert!(
        !answer.contains(SECRET) && !log.contains(SECRET),
        "{answer} {log}"
    );
    serde_json::from_str(&answer).unwrap()
}

impl Screen<'_> {
    /// Serves the host as the app does, until what this returns is closed.
    fn serve_others(&mut self) -> Reception {
        let Place::App(Ok(claimed)) = take_place(&self.folders.0.data, &[]) else {
            panic!("not the app");
        };
        let (reception, tasks) = claimed.serve(self.read(|view| view.core.clone()));
        self.keep(|_| {});
        self.app(|cx| do_for_others(tasks, cx));
        reception
    }

    /// The click in the popup. What it gets as an answer: `None` for a yes,
    /// and otherwise the error and what is said of it.
    fn send_login(&mut self, message: &str) -> Option<(String, String)> {
        let (data, message) = (self.folders.0.data.clone(), message.to_owned());
        let asked = thread::spawn(move || through_the_host(&data, &message));
        while !asked.is_finished() {
            self.cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
        let answer = asked.join().unwrap();
        if answer["ok"] == json!(true) {
            return None;
        }
        let text = |name: &str| answer[name].as_str().unwrap().to_owned();
        Some((text("error"), text("message")))
    }

    /// The saved sites, as the core has them.
    fn saved(&mut self) -> Vec<(String, Option<CookieSource>)> {
        let core = self.read(|view| view.core.clone());
        let sites = wait_for(core.cookie_sites(), PATIENCE).unwrap().unwrap();
        sites.into_iter().map(|it| (it.site, it.source)).collect()
    }
}

/// Cancel, then Import, then a request that has the cookie. Returns all that
/// was said on the way.
pub(super) fn from_click_to_download(screen: &mut Screen) -> Vec<String> {
    let before = screen.saved();
    let reception = screen.serve_others();
    assert_eq!(screen.send_login(FROM_EXTENSION), None);
    // The answer comes when the question is there, and not before.
    assert!(screen.is_asking());
    let mut said = screen.until_asked();
    assert_eq!(said[0], "Import cookies for example.com?");
    assert!(said[1].contains("sent only to example.com."), "{said:?}");
    let refused = ("refused".to_owned(), ONE_AT_A_TIME.to_owned());
    assert_eq!(screen.send_login(FROM_EXTENSION), Some(refused));
    screen.keys("escape");
    screen.a_while();
    assert!(!screen.is_asking());
    assert_eq!(screen.saved(), before);

    // The same for a server that there is. The other cookies stay those of
    // example.com, and are not taken.
    let members = Members::start(format!("member={SECRET}-member"));
    let here = FROM_EXTENSION.replace("www.example.com", "127.0.0.1");
    assert_eq!(screen.send_login(&here), None);
    let texts = screen.until_asked();
    assert_eq!(texts[0], "Import cookies for 127.0.0.1?");
    said.extend(texts);
    screen.keys("enter");
    // Not by the toast: there may be one of an earlier import.
    let one = ("127.0.0.1".to_owned(), Some(CookieSource::Extension));
    let end = Instant::now() + PATIENCE;
    while screen.saved() != [one.clone()] {
        assert!(Instant::now() < end, "timed out: {:?}", screen.saved());
        screen.a_while();
    }
    screen.until_it_says("Cookies for 127.0.0.1 imported.");
    said.extend(screen.told());

    let core = screen.read(|view| view.core.clone());
    let link = format!("{}/members.bin", members.base);
    let id = wait_for(core.add(AddRequest::new(link)), PATIENCE)
        .unwrap()
        .unwrap();
    screen.until("the download", |view| {
        (view.list.get(id)).is_some_and(|row| row.job.state == JobState::Completed)
    });
    assert!(members.asked().iter().all(|had_some| *had_some));
    reception.close();
    said
}

#[gpui::test]
fn a_login_goes_from_the_click_into_a_download(cx: &mut TestAppContext) {
    let mut screen = open("hand-over", cx);
    let said = from_click_to_download(&mut screen);
    assert!(!said.join("\n").contains(SECRET));
}

/// The add-on for Firefox sends the same without a word about itself.
#[gpui::test]
fn a_login_from_firefox_reaches_the_question(cx: &mut TestAppContext) {
    let mut screen = open("hand-over-firefox", cx);
    let reception = screen.serve_others();
    let mut message: Value = serde_json::from_str(FROM_EXTENSION).unwrap();
    message.as_object_mut().unwrap().remove("from").unwrap();
    assert_eq!(screen.send_login(&message.to_string()), None);
    assert!(screen.is_asking());
    assert_eq!(screen.until_asked()[0], "Import cookies for example.com?");
    let known = reception.browsers().known();
    let browsers: Vec<_> = known.iter().map(|one| one.from.browser()).collect();
    assert_eq!(browsers, [allmedia_ipc::Browser::Firefox]);
    screen.keys("escape");
    reception.close();
}

#[gpui::test]
fn what_is_in_the_way_is_answered_and_changes_nothing(cx: &mut TestAppContext) {
    let mut screen = open("hand-over-not", cx);
    let reception = screen.serve_others();
    let said = |screen: &mut Screen, message: &str, error: &str| {
        let (got, sentence) = screen.send_login(message).unwrap();
        assert_eq!(got, error, "{sentence}");
        assert!(!screen.is_asking() && screen.saved().is_empty());
        assert_eq!(screen.told(), [""; 0]);
        sentence
    };
    let message: Value = serde_json::from_str(FROM_EXTENSION).unwrap();
    let with = |change: &dyn Fn(&mut Value)| {
        let mut message = message.clone();
        change(&mut message);
        message.to_string()
    };
    let broken = with(&|m| m["cookies"][1]["value"] = format!("{SECRET}\r\nX: y").into());
    said(&mut screen, &broken, "bad_request");
    let too_many = with(&|m| m["cookies"] = vec![m["cookies"][1].clone(); 401].into());
    said(&mut screen, &too_many, "bad_request");
    let too_large = with(&|m| m["cookies"][1]["value"] = SECRET.repeat(1000).into());
    said(&mut screen, &too_large, "bad_request");
    // Only cookies of another site than that of the page.
    let others = with(&|m| m["site"] = "other.org".into());
    assert_eq!(
        said(&mut screen, &others, "refused"),
        "The browser has no login for this site that the app can use."
    );

    // The window asks something else.
    let id = screen.show_with("a.zip", JobState::Queued, 0);
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("delete");
    assert!(screen.asks().is_some());
    assert_eq!(said(&mut screen, FROM_EXTENSION, "refused"), ASKING);
    assert!(screen.asks().is_some());
    screen.keys("escape");
    let expired = screen.show_expired("b.zip", FailureKind::LinkExpired, Some(false));
    screen.view.update_in(screen.cx, |view, window, cx| {
        view.use_another_link(&[expired], window, cx);
    });
    assert!(screen.has_link_dialog());
    assert_eq!(said(&mut screen, FROM_EXTENSION, "refused"), ASKING);
    assert!(screen.has_link_dialog());
    screen.keys("escape");

    reception.close();
    said(&mut screen, FROM_EXTENSION, "not_running");
}

/// The window opens for a question, and only for that.
#[gpui::test]
fn a_login_is_asked_about_though_the_window_is_closed(cx: &mut TestAppContext) {
    let mut screen = open("hand-over-closed", cx);
    let reception = screen.serve_others();
    screen.app(|cx| cx.set_global(ThemeChoice::Dark));
    screen.download("/works.bin", 4 << 20, JobState::Downloading);
    screen.close();
    let mut others: Value = serde_json::from_str(FROM_EXTENSION).unwrap();
    others["site"] = "other.org".into();
    let (error, sentence) = screen.send_login(&others.to_string()).unwrap();
    assert_eq!(error, "refused");
    let none = "The browser has no login for this site that the app can use.";
    assert_eq!(sentence, none);
    assert!(screen.is_hidden() && !screen.is_asking());

    assert_eq!(screen.send_login(FROM_EXTENSION), None);
    assert!(!screen.is_hidden() && screen.is_asking());
    screen.follow();
    // It has the keys of the window that has just opened.
    screen.keys("enter");
    let one = ("example.com".to_owned(), Some(CookieSource::Extension));
    let end = Instant::now() + PATIENCE;
    while screen.saved() != [one.clone()] {
        assert!(Instant::now() < end, "timed out: {:?}", screen.saved());
        screen.a_while();
    }
    assert!(!screen.is_asking());
    reception.close();
}
