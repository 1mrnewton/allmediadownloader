//! What the app is opened with: its command line, and the links and files
//! that the system or another program hands to it.
//!
//! All of it is text, and [`read`] is the one place that says what a text
//! asks for. Web pages can write such links too, so none of them can do more
//! than add a download, and one of our own (`allmedia:`) does less: it only
//! puts a link into the link field.

pub(crate) mod options;

use std::path::{self, Path, PathBuf};

use allmedia_core::{CoreHandle, Url};
use allmedia_ipc::{Link, MAX_URL};
use gpui::{App, Application, AsyncApp};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::{
    format::{is_hidden, is_magnet},
    instance::{self, is_torrent_file},
    notices,
    sheet::decoded,
    tray,
};

/// Links with this scheme are the app's own.
const OWN: &str = "allmedia";

/// What the system hands to the app, each time one or several texts.
pub(crate) type Opened = UnboundedReceiver<Vec<String>>;

/// Hears what the system hands to the app from here on. macOS does that with
/// an event, for files too, and the first one can come before there is a core
/// or a window: it waits until [`serve`]. The other systems start the program
/// once more, and that one hands over its command line ([`instance`]).
///
/// On macOS a second process gets no further than that, so **a link it was
/// started for is lost**: it has handed over its command line, without the
/// link, and ended before this is called. The running app only shows its
/// window. macOS starts a second process for a second copy of the bundle, or
/// for `open -n`. Otherwise it gives the event to the one that runs.
pub(crate) fn listen(app: &Application) -> Opened {
    let (door, opened) = unbounded_channel();
    app.on_open_urls(move |texts| {
        // Nobody is there any more if the app could not start.
        let _ = door.send(texts);
    });
    opened
}

/// Does what the app was started with asks for, and then what the system hands
/// to it: once each, in turn.
///
/// What the system hands over shows the window at once, and stops a countdown:
/// the core can still be busy with what came before.
pub(crate) fn serve(started_with: Vec<Link>, mut opened: Opened, core: CoreHandle, cx: &App) {
    let (queue, mut in_turn) = unbounded_channel();
    cx.spawn(async move |cx| {
        while let Some(texts) = opened.recv().await {
            // Whoever opens something wants to see what comes of it.
            let _ = cx.update(|cx| {
                if texts.iter().any(|text| has_more(text)) {
                    notices::user_has_more(cx);
                }
                tray::show(cx);
            });
            if queue.send(texts).is_err() {
                return;
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        if !started_with.is_empty() {
            open(&core, started_with, cx).await;
        }
        while let Some(texts) = in_turn.recv().await {
            open(&core, texts.into_iter().map(Link::new).collect(), cx).await;
        }
    })
    .detach();
}

/// Whether the user wants something downloaded that is not in the list yet.
fn has_more(text: &str) -> bool {
    matches!(read(text), Wish::Add(_) | Wish::Offer(_))
}

async fn open(core: &CoreHandle, links: Vec<Link>, cx: &AsyncApp) {
    let left = instance::open(core, links).await;
    // Without the app there is nobody to tell.
    let _ = cx.update(|cx| {
        if !left.offered.is_empty() {
            tray::offer_links(&left.offered, cx);
        }
        if let Some(refused) = left.refused {
            tray::tell_refused(&refused, cx);
        }
    });
}

/// What a text from outside asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Wish {
    /// To add this: a link, or the whole path of a torrent file.
    Add(String),
    /// To put this link into the link field.
    Offer(String),
    /// To show the window, and nothing else.
    Show,
    /// Something the app does not do. This is the text to say why of.
    Nothing(String),
}

/// What `text` asks for. Whether a link that is to be added is any good is
/// for the core to say.
pub(crate) fn read(text: &str) -> Wish {
    let text = text.trim();
    let is = |scheme| after_scheme(text, scheme).is_some();
    if is("http") || is("https") || is_magnet(text) {
        return Wish::Add(text.to_owned());
    }
    if let Some(ours) = after_scheme(text, OWN) {
        return read_own(text, ours);
    }
    let file = if is("file") {
        file_of(text)
    } else {
        Some(PathBuf::from(text)).filter(|path| path.is_absolute())
    };
    match file.filter(|file| is_torrent_file(file)) {
        Some(file) => Wish::Add(file.to_string_lossy().into_owned()),
        None => Wish::Nothing(text.to_owned()),
    }
}

/// Of a command line with one of our own links on it, only that link. Of one
/// that begins with a magnet link, only the magnet links.
///
/// Windows starts the program with the link between quotes, for both kinds. A
/// page that writes a quote into one could end it there and put something
/// behind it: a link that would be added at once, which our own links must
/// never do, or a file on another computer, which [`file_of`] has a reason not
/// to ask for.
pub(crate) fn alone_if_own(mut args: Vec<String>) -> Vec<String> {
    if let Some(own) = args.iter().position(|arg| after_scheme(arg, OWN).is_some()) {
        return vec![args.swap_remove(own)];
    }
    // By the scheme alone, as Windows goes by that.
    let is_magnet = |arg: &String| after_scheme(arg, "magnet").is_some();
    if args.first().is_some_and(is_magnet) {
        args.retain(is_magnet);
    }
    args
}

/// The text of a command line argument, as another process can use it too: the
/// path of a torrent file with its folder in front, because the running app
/// has another working folder than the terminal it was typed in.
pub(crate) fn from_anywhere(arg: String) -> String {
    let is = |scheme| after_scheme(&arg, scheme).is_some();
    // A file link can do with one slash.
    let is_link = arg.contains("://") || is_magnet(&arg) || is(OWN) || is("file");
    if is_link || !is_torrent_file(Path::new(&arg)) {
        return arg;
    }
    match path::absolute(&arg) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => arg,
    }
}

/// What follows `scheme` and its colon. Schemes have no case.
fn after_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let (start, rest) = text.split_once(':')?;
    start.eq_ignore_ascii_case(scheme).then_some(rest)
}

/// The file on this computer that a `file:` link names. One on another
/// computer is not looked for: on Windows, asking for it hands that computer
/// a proof of the user's password.
fn file_of(link: &str) -> Option<PathBuf> {
    let link = Url::parse(link).ok()?;
    if !matches!(link.host_str(), None | Some("localhost")) {
        return None;
    }
    link.to_file_path().ok()
}

/// What one of our own links asks for: `allmedia:` alone or
/// `allmedia:add?url=…`. Some programs write slashes around the word.
/// Whatever else such a link says is not read, so that later versions can say
/// more: a header, a file name or a folder is not for a web page to choose.
fn read_own(link: &str, rest: &str) -> Wish {
    let nothing = || Wish::Nothing(link.to_owned());
    let rest = rest.split('#').next().unwrap_or_default();
    let (word, query) = rest.split_once('?').unwrap_or((rest, ""));
    match word.trim_matches('/') {
        "" if query.is_empty() => return Wish::Show,
        "add" => {}
        _ => return nothing(),
    }
    let mut links = query.split('&').filter_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == "url").then_some(value)
    });
    let (Some(one), None) = (links.next(), links.next()) else {
        return nothing();
    };
    match decoded(one).map(|link| link.trim().to_owned()) {
        Some(link) if is_one_link(&link) => {
            // The field takes what stands between spaces for links.
            Wish::Offer(link.replace(' ', "%20"))
        }
        // It can be a link of a kind that there are words for.
        Some(link) => Wish::Nothing(link),
        None => nothing(),
    }
}

/// Whether the text is one link that the app downloads from, with nothing in
/// it that would not be seen in the field.
fn is_one_link(text: &str) -> bool {
    let is_plain = |c: char| c == ' ' || !(c.is_whitespace() || c.is_control() || is_hidden(c));
    let is_link = match Url::parse(text) {
        Ok(url) => matches!(url.scheme(), "http" | "https" | "magnet"),
        Err(_) => false,
    };
    is_link && text.len() <= MAX_URL && text.chars().all(is_plain)
}

#[cfg(test)]
mod tests;
