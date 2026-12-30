//! Real processes. Each is this test program again, told by its environment
//! to run only [`role`] and which part to play there.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    env,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, Command, Stdio},
    time::Duration,
};

use allmedia_ipc::{Claim, Endpoint, Error, Event, Reply, Request, claim};
use support::{Folder, LIMIT, primary, secondary, send};
use tokio::time::{Instant, pause, resume};

const ROLE: &str = "IPC_TEST_ROLE";
const DATA: &str = "IPC_TEST_DATA";
/// The links to hand over, separated by spaces.
const LINKS: &str = "IPC_TEST_LINKS";
/// How many links an app waits for before it leaves.
const EXPECT: &str = "IPC_TEST_EXPECT";

/// The other side of the tests below; as a test of its own it does nothing.
/// Reports on stderr, one line per fact.
#[tokio::test]
async fn role() {
    let Ok(role) = env::var(ROLE) else {
        return;
    };
    let data = env::var_os(DATA).unwrap();
    let go = Path::new(&data).join("go");
    if role == "race" {
        eprintln!("ready");
        while !go.exists() {
            std::hint::spin_loop();
        }
    }
    let links = env::var(LINKS).unwrap_or_default();
    let endpoint = Endpoint::new(Path::new(&data)).unwrap();
    match claim(&endpoint).await.unwrap() {
        Claim::Primary(mut listener) => {
            eprintln!("primary");
            let expect: usize = env::var(EXPECT).map_or(0, |n| n.parse().unwrap());
            let mut got = 0;
            while expect == 0 || got < expect {
                if let Some(Event::Request { request, answer }) = listener.next().await {
                    if let Request::Add { links } = request {
                        got += links.len();
                        for link in links {
                            eprintln!("got {}", link.url);
                        }
                    }
                    answer.accept();
                }
            }
            listener.close().await;
        }
        Claim::Secondary(client) => {
            let request = Request::add(links.split(' '));
            match client.send(&request, LIMIT).await {
                Ok(Reply::Accepted) => eprintln!("accepted"),
                other => eprintln!("failed: {other:?}"),
            }
        }
    }
}

struct Process {
    child: Child,
    lines: BufReader<ChildStderr>,
}

impl Process {
    fn start(role: &str, data: &Path, more: &[(&str, &str)]) -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "role", "--nocapture"])
            .env(ROLE, role)
            .env(DATA, data)
            .envs(more.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stderr.take().unwrap());
        Self { child, lines }
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.lines.read_line(&mut line).unwrap();
        line.trim_end().to_owned()
    }

    /// Everything it still says until it ends.
    fn rest(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            match self.line() {
                line if line.is_empty() => break,
                line => lines.push(line),
            }
        }
        assert!(self.child.wait().unwrap().success(), "{lines:?}");
        lines
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn hand_over_three(data: &Path, second: &[(&str, &str)]) {
    let mut first = Process::start("app", data, &[(EXPECT, "3")]);
    assert_eq!(first.line(), "primary");
    let links = "https://a.example/1 https://a.example/2 magnet:?xt=urn:btih:3";
    let env = [&[(LINKS, links)], second].concat();
    let mut second = Process::start("app", data, &env);
    assert_eq!(second.rest(), ["accepted"]);
    let got: Vec<String> = links.split(' ').map(|link| format!("got {link}")).collect();
    assert_eq!(first.rest(), got);
}

#[test]
fn a_second_process_hands_three_links_to_the_first() {
    hand_over_three(Folder::new().path(), &[]);
}

fn long_path(folder: &Folder) -> PathBuf {
    let data = folder.path().join("a long name ".repeat(10)).join("data");
    assert!(data.as_os_str().len() > 108);
    data
}

#[test]
fn a_data_folder_with_a_long_path_works() {
    hand_over_three(&long_path(&Folder::new()), &[]);
}

/// The socket is then in the temporary folder of the first one.
#[test]
fn two_processes_with_different_temporary_folders_meet() {
    let folder = Folder::new();
    let other = folder.path().join("temp");
    std::fs::create_dir(&other).unwrap();
    let other = other.to_str().unwrap();
    hand_over_three(&long_path(&folder), &[("TMPDIR", other), ("TMP", other)]);
}

#[test]
fn of_twenty_at_once_one_is_the_app_and_gets_all_links() {
    let folder = Folder::new();
    let mut all: Vec<Process> = (0..20)
        .map(|n| {
            let link = format!("https://a.example/{n}");
            Process::start("race", folder.path(), &[(LINKS, &link), (EXPECT, "19")])
        })
        .collect();
    for process in &mut all {
        assert_eq!(process.line(), "ready");
    }
    std::fs::write(folder.path().join("go"), "").unwrap();

    let said: Vec<Vec<String>> = all.iter_mut().map(Process::rest).collect();
    let app = said.iter().position(|lines| lines[0] == "primary").unwrap();
    for (n, lines) in said.iter().enumerate() {
        if n != app {
            assert_eq!(lines, &["accepted"], "process {n}");
        }
    }
    let mut got = said[app][1..].to_vec();
    got.sort();
    let mut expected: Vec<String> = (0..20)
        .filter(|&n| n != app)
        .map(|n| format!("got https://a.example/{n}"))
        .collect();
    expected.sort();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn after_a_crash_the_next_one_is_the_app_at_once() {
    let folder = Folder::new();
    let mut first = Process::start("app", folder.path(), &[]);
    assert_eq!(first.line(), "primary");
    let endpoint = folder.endpoint();
    let client = secondary(&endpoint).await;
    assert_eq!(send(&client, &Request::Ping).await, Reply::Accepted);

    first.child.kill().unwrap();
    first.child.wait().unwrap();
    #[cfg(unix)]
    assert!(folder.socket().exists(), "a crash cleans nothing up");
    // The answer comes once the system has let go of what the process held.
    let nobody = client.send(&Request::Ping, LIMIT).await;
    assert!(matches!(nobody, Err(Error::NotRunning)), "{nobody:?}");

    // A stopped clock moves only when somebody waits for a time, and then by
    // the whole of it. So it shows any wait, however fast the machine is.
    pause();
    let started = Instant::now();
    let _listener = primary(&endpoint).await;
    assert_eq!(started.elapsed(), Duration::ZERO);
    resume();
    // And it is there for others.
    assert_eq!(send(&client, &Request::Ping).await, Reply::Accepted);
}
