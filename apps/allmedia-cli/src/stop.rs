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
    /// The user pressed Ctrl-C, or the system asked for the end. What that
    /// means for the download has been said by then.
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
            // What a shell reports for a program that Ctrl-C ended. The same for
            // the other signals: for a script they come to the same.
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

/// Every request to stop from now on, as a message: Ctrl-C, and what the
/// system sends to end a program. None of them ends the process any more, so
/// there is always an exit code of our own. Call it before the first words:
/// whoever reads those can press Ctrl-C.
///
/// Whoever gets more than one wants it to end at once. A terminal that is
/// closed is no such wish, and tells so up to three times: by itself, by its
/// shell, and when that ends. So it counts only if nothing came before it.
pub(crate) fn interrupts() -> Result<mpsc::UnboundedReceiver<()>> {
    let mut asked =
        Asked::listen().map_err(|e| Stop::failed(format!("couldn't listen for Ctrl-C: {e}")))?;
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut had_one = false;
        while let Some(by) = asked.next().await {
            if counts(by, &mut had_one) && tx.send(()).is_err() {
                break;
            }
        }
    });
    Ok(rx)
}

/// Whether this request is one to act on. `had_one`: another came before it.
fn counts(by: By, had_one: &mut bool) -> bool {
    !std::mem::replace(had_one, true) || by == By::Wish
}

/// What a request to stop comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// Somebody, or a program, wants this one to end.
    Wish,
    /// The terminal is being closed.
    Terminal,
}

/// The signals that ask a program to end.
#[cfg(unix)]
struct Asked {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
    /// `None`: this is to go on without its terminal.
    hangup: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl Asked {
    // Not `tokio::signal::ctrl_c`, which starts to listen at its first poll.
    fn listen() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        // Before anything listens: from then on it can't be told any more.
        let outlives_terminal = outlives_terminal();
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: match outlives_terminal {
                true => None,
                false => Some(signal(SignalKind::hangup())?),
            },
        })
    }

    async fn next(&mut self) -> Option<By> {
        let hangup = async {
            match &mut self.hangup {
                Some(hangup) => hangup.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            Some(()) = self.interrupt.recv() => Some(By::Wish),
            Some(()) = self.terminate.recv() => Some(By::Wish),
            Some(()) = hangup => Some(By::Terminal),
            else => None,
        }
    }
}

/// Whether this was started with `nohup`, or by something else that has it
/// ignore the end of its terminal. To listen for that would undo it. Only
/// `unsafe` code can ask the system, but a program inherits what its parent
/// ignores: a shell that lives through the signal has it from here.
#[cfg(unix)]
fn outlives_terminal() -> bool {
    use std::process::{Command, Stdio};
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", "kill -HUP $$"]);
    shell.stdin(Stdio::null()).stdout(Stdio::null());
    let ended = shell.stderr(Stdio::null()).status();
    ended.is_ok_and(|status| status.success())
}

/// What the console of Windows tells. Once it is closed, the system gives the
/// program a few seconds before it ends it.
#[cfg(windows)]
struct Asked {
    interrupt: tokio::signal::windows::CtrlC,
    stop: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
    log_off: tokio::signal::windows::CtrlLogoff,
    shut_down: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
impl Asked {
    fn listen() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
        Ok(Self {
            interrupt: ctrl_c()?,
            stop: ctrl_break()?,
            close: ctrl_close()?,
            log_off: ctrl_logoff()?,
            shut_down: ctrl_shutdown()?,
        })
    }

    async fn next(&mut self) -> Option<By> {
        tokio::select! {
            Some(()) = self.interrupt.recv() => Some(By::Wish),
            Some(()) = self.stop.recv() => Some(By::Wish),
            Some(()) = self.close.recv() => Some(By::Terminal),
            Some(()) = self.log_off.recv() => Some(By::Terminal),
            Some(()) = self.shut_down.recv() => Some(By::Terminal),
            else => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_terminal_cuts_no_save_short() {
        use By::{Terminal, Wish};
        for (requests, acted_on) in [
            (&[Wish, Wish][..], &[true, true][..]),
            (&[Wish, Terminal], &[true, false]),
            (&[Terminal, Terminal, Terminal], &[true, false, false]),
            (&[Terminal, Terminal, Wish], &[true, false, true]),
        ] {
            let mut had_one = false;
            let told = requests.iter().map(|by| counts(*by, &mut had_one));
            assert!(told.eq(acted_on.iter().copied()), "{requests:?}");
        }
    }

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
