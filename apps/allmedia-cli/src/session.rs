//! One core at work for one command, from its start until it has let go of its
//! database.

use std::fmt::Display;

use allmedia_core::{Core, CoreConfig, CoreError, CoreEvent, CoreHandle, JobId, JobState, JobView};
use tokio::sync::{
    broadcast::{self, error::RecvError, error::TryRecvError},
    mpsc,
};

use crate::{failure, record::CLOSE_WAIT, ui::Screen, wait::Look};

/// What the core answers. Its errors are not in the user's words yet.
pub(crate) type Answer<T> = std::result::Result<T, CoreError>;

/// The two ends of the user: what is on the screen, and Ctrl-C.
#[derive(Debug)]
pub(crate) struct Front {
    pub(crate) screen: Screen,
    pub(crate) look: Look,
    pub(crate) interrupts: mpsc::UnboundedReceiver<()>,
}

#[derive(Debug)]
pub(crate) struct Session<'a> {
    pub(crate) front: &'a mut Front,
    pub(crate) core: CoreHandle,
    events: broadcast::Receiver<CoreEvent>,
    /// The core has stopped. Nothing may be asked of it from then on: a
    /// question that arrives while it goes away may never be answered.
    stopped: bool,
    /// Why the core couldn't save everything when it stopped.
    unsaved: Option<String>,
}

/// What happens next.
#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "there is never more than one")]
pub(crate) enum Next {
    Event(CoreEvent),
    /// There were too many events to keep. The core's list has what they
    /// said.
    Lagged,
    /// Ctrl-C.
    Interrupted,
}

impl<'a> Session<'a> {
    pub(crate) async fn start(config: CoreConfig, front: &'a mut Front) -> Answer<Self> {
        let core = Core::spawn(config).await?;
        Ok(Self {
            front,
            events: core.subscribe(),
            core,
            stopped: false,
            unsaved: None,
        })
    }

    pub(crate) fn screen(&mut self) -> &mut Screen {
        &mut self.front.screen
    }

    /// Says something that stays on the screen.
    pub(crate) fn say(&mut self, text: impl Display) {
        self.front.screen.say(text);
    }

    /// Waits for the next event or Ctrl-C. `looking`: it isn't known yet what
    /// is behind the link, and the user is told how long that takes.
    pub(crate) async fn next(&mut self, looking: bool) -> Answer<Next> {
        let Front {
            screen,
            look,
            interrupts,
        } = &mut *self.front;
        loop {
            tokio::select! {
                Some(()) = interrupts.recv() => return Ok(Next::Interrupted),
                event = self.events.recv() => return match event {
                    Ok(event) => Ok(Next::Event(event)),
                    Err(RecvError::Lagged(_)) => Ok(Next::Lagged),
                    Err(RecvError::Closed) => Err(CoreError::Shutdown),
                },
                () = look.goes_on(), if looking => look.tell(screen, self.core.limited().as_ref()),
            }
        }
    }

    pub(crate) async fn find(&self, id: JobId) -> Answer<JobView> {
        let jobs = self.core.list().await?;
        jobs.into_iter()
            .find(|j| j.id == id)
            .ok_or(CoreError::NoSuchJob(id))
    }

    /// Ctrl-C: the core pauses what is running and saves it. A second Ctrl-C
    /// doesn't wait for that. Returns the core's last words.
    pub(crate) async fn pause(&mut self) -> Vec<CoreEvent> {
        // A second one is only what comes after these words. Some programs send
        // a signal to this process and then to its whole group.
        while self.front.interrupts.try_recv().is_ok() {}
        self.say("Pausing… (press Ctrl-C again to stop immediately)");
        let answer = tokio::select! {
            answer = self.core.shutdown() => answer,
            Some(()) = self.front.interrupts.recv() => {
                self.say(
                    "Stopped immediately. The same command goes on from the last save, \
                     if there is one.",
                );
                std::process::exit(130);
            }
        };
        self.has_stopped(answer);
        let mut last = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => last.push(event),
                Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => return last,
            }
        }
    }

    /// Stops the core, unless it has stopped already.
    pub(crate) async fn shut_down(&mut self) {
        if !self.stopped {
            let answer = self.core.shutdown().await;
            self.has_stopped(answer);
        }
    }

    /// Keeps what the core said when it stopped.
    fn has_stopped(&mut self, answer: Answer<()>) {
        self.stopped = true;
        self.unsaved = answer.err().map(|e| failure::core_words(&e));
    }

    /// Why the core couldn't save everything when it stopped.
    pub(crate) fn unsaved(&self) -> Option<&str> {
        self.unsaved.as_deref()
    }

    /// Whether one of these jobs has something in a folder that is away still,
    /// so that a try would come to nothing. The core knows its folders again.
    pub(crate) async fn is_away(&self, jobs: &[JobView]) -> Answer<bool> {
        for job in jobs {
            if self.core.waits_for_folder(job.id).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes a job off the core's list, and says whether that worked.
    pub(crate) async fn forget(&self, job: &JobView) -> bool {
        !self.stopped && self.remove(job).await.is_ok()
    }

    /// Takes a job off the core's list. The files that it has finished stay.
    pub(crate) async fn remove(&self, job: &JobView) -> Answer<()> {
        // To the core, the files of a torrent that are to be empty are
        // finished as soon as they are made. Before anything is downloaded
        // they are only in the way of the next run.
        let is_torrent = job.details.torrent.is_some();
        let is_new = job.state != JobState::Completed && failure::saved(job) == 0;
        self.core.remove(job.id, is_torrent && is_new).await?;
        Ok(())
    }

    /// Stops the core and waits until it has let go of its database.
    pub(crate) async fn close(mut self) {
        // What it says now changes nothing: nothing was promised.
        self.shut_down().await;
        let Self {
            core, mut events, ..
        } = self;
        drop(core);
        // The core holds the other end of the events for as long as it lives.
        let closed = async { while !matches!(events.recv().await, Err(RecvError::Closed)) {} };
        let _ = tokio::time::timeout(CLOSE_WAIT, closed).await;
    }
}
