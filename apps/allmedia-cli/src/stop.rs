//! How a command ends that has not done all it was asked, and the exit code
//! that tells a script. The codes are part of the tool: `args::USAGE` lists
//! them, so change both or neither.

use allmedia_core::CoreError;
use tokio::sync::mpsc;

use crate::{
    Result,
    failure::{core_words, plain},
};

/// Why the command ends. Success is not here: it is `Ok`, with the code 0,
/// and `amd get` answers it only when every file asked for is complete.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The command line is wrong. That mostly shows before the site is asked
    /// for anything; that a list has no such item only shows after it.
    Usage(Words),
    /// It was tried and did not work. One file of several that is missing is
    /// enough.
    Failed(Words),
    /// The user pressed Ctrl-C. What that means for the download has been
    /// said by then.
    Interrupted,
}

/// What the user reads.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Words {
    /// What is wrong: goes behind `error: `, and into the log.
    pub(crate) why: String,
    /// What to do about it, or what happens next. On a line of its own.
    pub(crate) next: Option<String>,
}

impl Stop {
    pub(crate) fn usage(why: impl Into<String>) -> Self {
        Self::Usage(Words::new(why))
    }

    pub(crate) fn failed(why: impl Into<String>) -> Self {
        Self::Failed(Words::new(why))
    }

    /// The record of this download, which no other shares, is open.
    pub(crate) fn in_use() -> Self {
        Self::failed("this download is already running in another terminal")
    }

    /// The same, with advice below the error.
    pub(crate) fn with_next(self, next: impl Into<String>) -> Self {
        let add = |words: Words| Words {
            next: Some(next.into()),
            ..words
        };
        match self {
            Self::Usage(words) => Self::Usage(add(words)),
            Self::Failed(words) => Self::Failed(add(words)),
            Self::Interrupted => Self::Interrupted,
        }
    }

    /// The same, with `advice` before what it says there already.
    pub(crate) fn with_first(self, advice: impl Into<String>) -> Self {
        let mut next = advice.into();
        if let Some(rest) = self.words().and_then(|words| words.next.as_deref()) {
            next = format!("{next}\n{rest}");
        }
        self.with_next(next)
    }

    pub(crate) fn code(&self) -> u8 {
        match self {
            Self::Failed(_) => 1,
            Self::Usage(_) => 2,
            // What a shell reports for a program that Ctrl-C ended.
            Self::Interrupted => 130,
        }
    }

    /// `None`: there is nothing left to say.
    pub(crate) fn words(&self) -> Option<&Words> {
        match self {
            Self::Usage(words) | Self::Failed(words) => Some(words),
            Self::Interrupted => None,
        }
    }
}

impl Words {
    /// `why` may end in the words of the system, number and all.
    fn new(why: impl Into<String>) -> Self {
        Self {
            why: plain(&why.into()),
            next: None,
        }
    }
}

impl From<CoreError> for Stop {
    fn from(e: CoreError) -> Self {
        // Every download has a database of its own, so it is this one.
        if e.is_in_use() {
            return Self::in_use();
        }
        if let CoreError::TooManyItems { max } = e {
            return Self::usage(format!(
                "one command can take no more than {max} items of a list"
            ))
            .with_next(format!("Choose fewer with --items: 1-{max}, for example."));
        }
        Self::failed(core_words(&e))
    }
}

/// Every Ctrl-C from now on, as a message. It doesn't end the process any
/// more, so there is always an exit code of our own. Call it before the first
/// words: whoever reads those can press Ctrl-C.
pub(crate) fn interrupts() -> Result<mpsc::UnboundedReceiver<()>> {
    // Not `tokio::signal::ctrl_c`, which starts to listen at its first poll.
    #[cfg(unix)]
    let pressed = {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::interrupt())
    };
    #[cfg(windows)]
    let pressed = tokio::signal::windows::ctrl_c();
    let mut pressed =
        pressed.map_err(|e| Stop::failed(format!("couldn't listen for Ctrl-C: {e}")))?;
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move { while pressed.recv().await.is_some() && tx.send(()).is_ok() {} });
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No site that is read today has a list as long as that, so this can't
    /// be a test of the whole command.
    #[test]
    fn more_items_than_the_core_takes_are_a_wrong_command() {
        let stop = Stop::from(CoreError::TooManyItems { max: 10_000 });
        assert_eq!(stop.code(), 2);
        let words = Words {
            why: "one command can take no more than 10000 items of a list".into(),
            next: Some("Choose fewer with --items: 1-10000, for example.".into()),
        };
        assert_eq!(stop, Stop::Usage(words));
    }
}
