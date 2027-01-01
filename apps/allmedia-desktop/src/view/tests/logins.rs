//! Downloads that need a login, from their row to the file: over a core and
//! servers that are real, with cookies that are made up here.

use std::{
    cell::RefCell,
    env, fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

use allmedia_extract::ExtractError;
use gpui::Task;

use super::{super::commands::Command as Act, choosing::Site, hand_over, *};
use crate::{
    cookies::tests::{SECRET, VALID, cookies_txt},
    testing::{NATIVE_HOST, native_host},
};

const FILM: &str = "what is in the film";

/// A server with one file, for whoever sends the right cookie. All others get
/// a 401, or what it was started with.
pub(super) struct Members {
    pub(super) base: String,
    /// The requests, and whether each had a cookie.
    requests: Arc<Mutex<Vec<bool>>>,
}

impl Members {
    pub(super) fn start(cookie: String) -> Self {
        Self::refusing(cookie, "401 Unauthorized")
    }

    fn refusing(cookie: String, status: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::<Mutex<Vec<bool>>>::default();
        let log = requests.clone();
        // It ends with the process of the tests.
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (cookie, log) = (cookie.clone(), log.clone());
                thread::spawn(move || answer(socket, &cookie, status, &log));
            }
        });
        Self { base, requests }
    }

    pub(super) fn asked(&self) -> Vec<bool> {
        self.requests.lock().unwrap().clone()
    }
}

fn answer(mut socket: TcpStream, cookie: &str, refusal: &str, log: &Mutex<Vec<bool>>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if socket.read_exact(&mut byte).is_err() {
            return;
        }
        request.push(byte[0]);
    }
    let request = String::from_utf8_lossy(&request);
    let has_some = request.to_lowercase().contains("\r\ncookie:");
    log.lock().unwrap().push(has_some);
    let (status, body) = match request.contains(cookie) {
        true => ("200 OK", FILM),
        false => (refusal, "sign in"),
    };
    let _ = write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl Screen<'_> {
    /// Has the next picker answer with this file.
    fn picks(&mut self, file: PathBuf) {
        let file = RefCell::new(Some(file));
        self.view.update(self.cx, |view, _| {
            view.pick_path = Rc::new(move |_, _, _| Task::ready(file.take()));
        });
    }

    fn data(&self) -> PathBuf {
        self.folders.0.data.clone()
    }

    /// Puts a download in the list that has failed for want of a login.
    pub(super) fn show_needing(&mut self, name: &str) -> JobId {
        let reason = "login required".to_owned();
        let id = self.show(name, JobState::Failed { reason });
        let mut job = self.read(|view| view.list.get(id).unwrap().job.clone());
        job.details.failure = Some(FailureKind::SignInNeeded);
        self.change(CoreEvent::Added(job));
        id
    }

    fn message(&mut self, id: JobId) -> String {
        self.read(|view| {
            let row = view.list.get(id).unwrap();
            row.failure_message(&view.surroundings()).unwrap()
        })
    }

    /// Whether the row leads to the import. If not, it can be tried again.
    fn offers_import(&mut self, id: JobId) -> bool {
        self.read(|view| {
            let row = view.list.get(id).unwrap();
            row.needs_login() && !row.has_new_login(&view.surroundings())
        })
    }

    pub(super) fn until_failed(&mut self, id: JobId, sentence: &str) {
        self.until(sentence, |view| {
            let row = view.list.get(id);
            let said = row.and_then(|row| row.failure_message(&view.surroundings()));
            said.as_deref() == Some(sentence)
        });
    }

    /// Lets it work until there is a toast with this sentence.
    pub(super) fn until_it_says(&mut self, sentence: &str) {
        let end = Instant::now() + PATIENCE;
        while !self.told().iter().any(|text| text == sentence) {
            assert!(Instant::now() < end, "timed out waiting for: {sentence}");
            self.cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// What the dialog says, once it is open.
    pub(super) fn until_asked(&mut self) -> Vec<String> {
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            let importer = self.read(|view| view.logins.importer.clone());
            let texts = importer.read_with(self.cx, |importer, cx| importer.texts(cx));
            if let Some(texts) = texts {
                return texts;
            }
            assert!(Instant::now() < end, "timed out waiting for the question");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn is_asking(&mut self) -> bool {
        self.view
            .read_with(self.cx, |view, cx| view.asks_for_cookies(cx))
    }
}

/// A file with cookies of three sites, those of this machine among them.
fn file(folder: &Path, name: &str, value: &str) -> PathBuf {
    let hosts = [
        ("one.example", VALID),
        ("127.0.0.1", VALID),
        ("two.example", VALID),
    ];
    let file = cookies_txt(folder, name, &hosts);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("value-", &format!("{value}-"))).unwrap();
    file
}

/// From the refusal to the file, once with a login that has ended. Returns
/// all that was said on the way.
fn get_past_the_login(screen: &mut Screen, members: &Members) -> Vec<String> {
    let mut said = Vec::new();
    let link = format!("{}/film.bin", members.base);
    let core = screen.read(|view| view.core.clone());
    let id = wait_for(core.add(AddRequest::new(link)), PATIENCE)
        .unwrap()
        .unwrap();
    let sentence = "127.0.0.1 needs a login (401). Import your cookies for this site, then retry.";
    screen.until_failed(id, sentence);
    assert!(screen.offers_import(id));
    assert!(members.asked().iter().all(|had_some| !had_some));

    let ended = file(&screen.data(), "ended.txt", "ended");
    screen.picks(ended);
    screen.click("cookies film.bin");
    let texts = screen.until_asked();
    assert_eq!(texts[0], "Import cookies from this file?");
    // The row's site is chosen, of all that are in the file.
    assert!(texts[1].contains("sent only to 127.0.0.1."), "{texts:?}");
    said.extend(texts);
    screen.keys("enter");
    screen.until_failed(
        id,
        "There are cookies for this site now. Retry to use them.",
    );
    assert_eq!(screen.told(), ["Cookies for 127.0.0.1 imported."]);
    said.extend(screen.told());
    said.push(screen.message(id));
    // Nothing starts by itself.
    let asked = members.asked().len();
    screen.a_while();
    assert_eq!(members.asked().len(), asked);
    assert!(!screen.offers_import(id));

    screen.click("retry film.bin");
    screen.until_failed(
        id,
        "Your saved login for this site no longer works (401). Import new cookies, then retry.",
    );
    said.push(screen.message(id));
    assert!(screen.offers_import(id));
    assert!(members.asked()[asked..].iter().all(|had_some| *had_some));

    // What the user can take along of it.
    screen.press("row film.bin", MouseButton::Right);
    screen.click("item Copy details");
    let copied = screen.cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(copied.contains("401"), "{copied}");
    said.push(copied);

    let right = file(&screen.data(), "right.txt", "right");
    screen.picks(right);
    screen.click("cookies film.bin");
    let texts = screen.until_asked();
    let replaces = "They replace the cookies saved for 127.0.0.1.";
    assert!(texts.iter().any(|text| text == replaces), "{texts:?}");
    said.extend(texts);
    screen.keys("enter");
    screen.until_failed(
        id,
        "There are cookies for this site now. Retry to use them.",
    );
    screen.click("retry film.bin");
    screen.until_state(id, "Done");
    let job = screen.read(|view| view.list.get(id).unwrap().job.clone());
    assert_eq!(
        fs::read_to_string(job.dest.as_ref().unwrap()).unwrap(),
        FILM
    );
    said.push(format!("{job:?}"));
    let sites = wait_for(core.cookie_sites(), PATIENCE).unwrap().unwrap();
    assert_eq!(sites.len(), 1, "the other two stay in the file");
    said.push(format!("{sites:?}"));
    said
}

#[gpui::test]
fn a_file_behind_a_login_comes_after_the_import(cx: &mut TestAppContext) {
    let members = Members::start(format!("=right-{SECRET}"));
    let mut screen = open("login-401", cx);
    let said = get_past_the_login(&mut screen, &members);
    let with_one = said.iter().find(|text| text.contains(SECRET));
    assert_eq!(with_one, None);
}

/// The site itself says it, and not a status. The menu of the row and the
/// keyboard lead there as well.
#[gpui::test]
fn a_private_post_offers_the_import_in_its_menu_too(cx: &mut TestAppContext) {
    let ground = Ground::new("login-post");
    let site = Site::new(&ground.server);
    let config = site.config(&ground);
    site.set(|_| Err(ExtractError::LoginRequired));
    let link = ground.server.url_for("/watch/post");
    let mut screen = open_on(ground, config, cx);
    let core = screen.read(|view| view.core.clone());
    let id = wait_for(core.add(AddRequest::new(link)), PATIENCE)
        .unwrap()
        .unwrap();
    screen.until_failed(
        id,
        "This post is private or needs a login. Import your cookies for this site, then retry.",
    );
    assert!(screen.offers_import(id));

    let cookies = file(&screen.data(), "cookies.txt", "a");
    screen.select(&[id]);
    screen.focus_list();
    screen.picks(cookies.clone());
    screen.keys("alt-enter");
    screen.click("item Import cookies…");
    let texts = screen.until_asked();
    assert!(texts[1].contains("sent only to 127.0.0.1."), "{texts:?}");
    // It covers the window: nothing behind it takes a key or a press.
    let filter = screen.read(|view| view.filter);
    screen.keys("secondary-2 secondary-l backspace");
    let name = screen.read(|view| view.list.get(id).unwrap().job.name.clone());
    let row: &'static str = format!("row {name}").leak();
    screen.press(row, MouseButton::Right);
    assert!(!screen.has_menu() && screen.asks().is_none());
    assert!(screen.is_asking() && screen.read(|view| view.filter) == filter);
    // Without a word it is over, and the keyboard is back in the list.
    screen.keys("escape");
    assert!(!screen.is_asking() && screen.list_has_focus());
    assert!(screen.offers_import(id));

    screen.picks(cookies);
    screen.view.update_in(screen.cx, |view, window, cx| {
        view.perform(Act::ImportCookies, &[id], window, cx);
    });
    screen.until_asked();
    screen.keys("enter");
    screen.until_it_says("Cookies for 127.0.0.1 imported.");
    assert!(!screen.offers_import(id));
    // The keys of a failed row are what they were: Space tries it again.
    assert!(screen.list_has_focus());
    screen.keys("space");
    screen.until("another try", |view| {
        let row = view.list.get(id).unwrap();
        row.needs_login() && !row.has_new_login(&view.surroundings())
    });
}

/// A 403 can mean anything. The row says that the login was sent, and leaves
/// the import to its menu.
#[gpui::test]
fn a_403_with_a_saved_login_does_not_say_that_it_is_dead(cx: &mut TestAppContext) {
    let members = Members::refusing(format!("=right-{SECRET}"), "403 Forbidden");
    let mut screen = open("login-403", cx);
    let link = format!("{}/film.bin", members.base);
    let core = screen.read(|view| view.core.clone());
    let id = wait_for(core.add(AddRequest::new(link)), PATIENCE)
        .unwrap()
        .unwrap();
    screen.until_failed(
        id,
        "127.0.0.1 refused the download (403). The link may have expired or need a login.",
    );
    assert!(!screen.offers_import(id));

    let import = |screen: &mut Screen, value: &str| {
        let cookies = file(&screen.data(), &format!("{value}.txt"), value);
        screen.picks(cookies);
        screen.press("row film.bin", MouseButton::Right);
        screen.click("item Import cookies…");
        screen.until_asked();
        screen.keys("enter");
        screen.until_it_says("Cookies for 127.0.0.1 imported.");
    };
    import(&mut screen, "ended");
    screen.click("retry film.bin");
    let sentence = "127.0.0.1 refused the download (403), with your saved login too. Retry, or \
                    import new cookies.";
    screen.until_failed(id, sentence);
    assert!(!screen.offers_import(id));

    import(&mut screen, "right");
    screen.until_failed(
        id,
        "There are cookies for this site now. Retry to use them.",
    );
    screen.click("retry film.bin");
    screen.until_state(id, "Done");
}

/// A file that is of no use says so in the window it was picked in.
#[gpui::test]
fn a_file_without_cookies_is_said_in_a_toast(cx: &mut TestAppContext) {
    let mut screen = open("login-useless", cx);
    let id = screen.show_needing("post.mp4");
    let empty = cookies_txt(&screen.data(), "empty.txt", &[]);
    screen.picks(empty);
    screen.click("cookies post.mp4");
    screen.until_it_says("There are no cookies in this file.");
    assert!(!screen.is_asking() && screen.offers_import(id));
}

const ROLE: &str = "ALLMEDIA_DESKTOP_TEST_COOKIES";

/// The whole way in a process of its own, which has a log. On its own it does
/// nothing.
#[test]
#[ignore = "a part of another test, which starts it itself"]
fn role() {
    if env::var_os(ROLE).is_none() {
        return;
    }
    let members = Members::start(format!("=right-{SECRET}"));
    let mut cx = TestAppContext::single();
    let mut screen = open("login-log", &mut cx);
    let log = crate::log::start(&screen.data()).unwrap();
    let mut said = get_past_the_login(&mut screen, &members);
    let empty = write_letter(&screen.data());
    screen.picks(empty);
    let id = screen.show_needing("post.mp4");
    screen.click("cookies post.mp4");
    let refused = "This isn’t a cookies.txt file.";
    screen.until_it_says(refused);
    said.extend(hand_over::from_click_to_download(&mut screen));
    let said = said.join("\n") + &screen.told().join("\n") + &screen.message(id);
    println!("says: {}", said.replace('\n', "\nsays: "));
    let log = fs::read_to_string(log).unwrap();
    println!("logs: {}", log.replace('\n', "\nlogs: "));
    println!("the end");
}

/// No cookies, and still something that nobody else has to read.
fn write_letter(folder: &Path) -> PathBuf {
    crate::cookies::tests::write(folder, "letter.txt", &format!("Dear {SECRET},\nhello\n"))
}

/// Neither the name nor the value of a cookie is in the window, in what its
/// parts say of themselves, on the clipboard or in the log, which says all it
/// can here.
#[test]
fn no_cookie_is_ever_shown_or_logged() {
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "view::tests::logins::role", "--ignored"])
        .arg("--nocapture")
        .env(ROLE, "1")
        .env(NATIVE_HOST, native_host())
        .env("ALLMEDIA_LOG", "debug")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("the end"), "{said}{errors}");
    // It does listen.
    for part in [
        "says: Cookies for 127.0.0.1 imported.",
        "says: Import cookies for example.com?",
        "cookies of a site",
        "logs: ",
        "401",
        "DEBUG",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let mut lines = said.lines().chain(errors.lines());
    assert_eq!(lines.find(|line| line.contains(SECRET)), None);
}
