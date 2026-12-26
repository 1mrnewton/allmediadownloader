use std::{error::Error, fmt, time::Duration};

use allmedia_extract::ExtractError;
use allmedia_js::JsError;
use allmedia_net::shown;

/// The longest message about a fault, in characters. Parts of it are chosen
/// by the script.
const MAX_MESSAGE: usize = 300;

/// How a script came to no result.
pub enum Failure {
    /// An answer all the same: the script says why there is nothing to get, or
    /// the host of the link could not be reached. The built-in extractor is
    /// not asked.
    Site(ExtractError),
    /// The script is no use for this link. The built-in extractor is tried.
    Script(Fault),
}

/// What is wrong with a script, or with what it asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Fault {
    /// It says that the site is not what it knows. Holds its own words.
    Changed(String),
    /// It could not be run to its end: it threw, or went over the time of a
    /// step or the memory, or gave back what is no plain value.
    Sandbox(JsError),
    /// Its answer is not one that the contract has. Says what and where.
    Answer(String),
    /// It asked for a link it may not ask, or was led to one. Holds the link
    /// without its query.
    NotAllowed(String),
    /// A host other than that of the link gave no whole reply, or that host
    /// gave none over `https` when the link is an `http` one. Holds the reason,
    /// without the query of a link.
    NoReply(String),
    /// Something is larger than allowed: what, and how many bytes it may have.
    TooLarge(&'static str, usize),
    /// It still wanted to make a request at its last step.
    TooManySteps(usize),
    /// It took longer than this for the link.
    TooSlow(Duration),
    /// It was not started, because too many scripts that were given up on are
    /// still running.
    Busy,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Changed(why) if why.is_empty() => "the script says the site changed".into(),
            Self::Changed(why) => format!("the script says the site changed: {why}"),
            Self::Sandbox(e) => e.to_string(),
            Self::Answer(what) => format!("the script's answer can't be used: {what}"),
            Self::NotAllowed(link) => format!("the script may not ask {link}"),
            Self::NoReply(why) => format!("the script got no reply: {why}"),
            Self::TooLarge(what, most) => format!("{what} is larger than {most} bytes"),
            Self::TooManySteps(most) => format!("the script came to no end in {most} steps"),
            Self::TooSlow(most) => format!("the script came to no end in {most:?}"),
            Self::Busy => "scripts that were given up on are still running".into(),
        };
        f.write_str(&cut(&text, MAX_MESSAGE))
    }
}

impl Error for Fault {}

impl From<Fault> for Failure {
    fn from(fault: Fault) -> Self {
        Self::Script(fault)
    }
}

// By hand: a link can have a token in its query. `Unsupported` is the only
// error with a link that a script can end with.
impl fmt::Debug for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Site(ExtractError::Unsupported(link)) => f
                .debug_tuple("Site")
                .field(&format_args!("Unsupported({:?})", shown(link)))
                .finish(),
            Self::Site(e) => f.debug_tuple("Site").field(e).finish(),
            Self::Script(e) => f.debug_tuple("Script").field(e).finish(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Site(e) => e.fmt(f),
            Self::Script(e) => e.fmt(f),
        }
    }
}

impl Error for Failure {}

/// The first `most` characters of a text on one line, for a message.
pub(crate) fn cut(text: &str, most: usize) -> String {
    let plain = |c: char| if c.is_control() { ' ' } else { c };
    text.trim().chars().take(most).map(plain).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_one_short_line() {
        let fault = Fault::Changed(format!("no\nplayer\u{1b}[31m{}", "é".repeat(5000)));
        let text = fault.to_string();
        assert!(text.starts_with("the script says the site changed: no player"));
        assert_eq!(text.chars().count(), MAX_MESSAGE);
        assert!(!text.contains(char::is_control));
        let silent = Fault::Changed(String::new()).to_string();
        assert_eq!(silent, "the script says the site changed");
    }

    #[test]
    fn debug_output_shows_no_secrets() {
        let link = "https://me:pw77@files.example/p?token=hunter2";
        let error = ExtractError::Unsupported(link.parse().unwrap());
        let text = format!("{:?}", Failure::Site(error));
        assert_eq!(text, r#"Site(Unsupported("https://files.example/p"))"#);
    }
}
