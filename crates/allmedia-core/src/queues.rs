//! The queues. How to use them is said in the documentation of the crate.
//!
//! ## What is in which queue
//!
//! Every job is in exactly one queue that exists, at any moment:
//!
//! - A job's record names its queue. One that names a queue which isn't there
//!   is in the main one, and [`Queues::adopt`] sees to that when a database is
//!   loaded.
//! - Whatever is changed here is in the database before it is in memory, and
//!   in one step of the database. So if it can't be saved, nothing has changed,
//!   and a crash leaves it done or not done. In that it is like a setting, and
//!   unlike the progress of a job, which counts whether or not it is saved.
//! - Deleting a queue moves its jobs in the same step.
//!
//! ## Who starts next
//!
//! There is one list of jobs, and each queue goes through it for its own: the
//! first of them that can start gets the next free place of the queue. A job
//! holds a place of the queue it is in now, exactly while it has a run that is
//! more than a look at its link (`Entry::is_reading`). So one that is moved
//! while it runs holds one there from then on, and none where it was, also if
//! that makes more than are to run at once.
//!
//! ## Stopped queues
//!
//! A stopped queue starts nothing, but links are looked at. What runs in it at
//! that moment is to come to its end (`Entry::is_to_end`), also if it has to go
//! through the queue again on its way: after the network was gone, outside of
//! the times for downloads, or because its link has turned out to be a torrent.
//!
//! That is over when the job is complete, when it has failed for another reason
//! than the network, when it asks its user something, and when the user pauses
//! it, also if they take that back at once. If it is put in the queue again
//! after that, it waits there like the others. It is over too after a restart,
//! for nothing of this is saved, and after a move to another queue that is
//! stopped, unless the job runs at that moment.

mod name;

use std::sync::Arc;

use allmedia_settings::DOWNLOADS_AT_ONCE;
use allmedia_store::{JobRecord, QueueRecord, Store, StoreError};
use tokio::sync::oneshot;

use crate::{Command, CoreError, CoreHandle, JobId, QueueId};

/// The most queues there can be, with the main one.
pub const MAX_QUEUES: usize = 20;

/// The most characters the name of a queue can have.
pub const MAX_QUEUE_NAME: usize = 60;

/// The setting that says that the main queue is stopped. Everything else about
/// it is a setting of the user's, or can't be changed.
const MAIN_IS_STOPPED: &str = "main_queue_is_stopped";

/// Downloads that wait for each other. See [above](crate#queues).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Queue {
    pub id: QueueId,
    /// As the user has typed it. That of the main queue is empty, for the app
    /// has its own word for it.
    pub name: String,
    /// How many of its downloads run at once. That of the main queue is
    /// [`crate::settings::Values::downloads_at_once`], or
    /// [`crate::CoreConfig::max_active`] if that is given.
    pub at_once: u32,
    /// It starts nothing until [`CoreHandle::start_queue`].
    pub is_stopped: bool,
}

/// What is to be another about a queue ([`CoreHandle::change_queue`]). `None`
/// leaves it as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueChange {
    pub name: Option<String>,
    pub at_once: Option<u32>,
}

/// Why a queue can't be as the user wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum QueueProblem {
    /// The name is empty, or has nothing but spaces.
    NoName,
    /// The name has more than [`MAX_QUEUE_NAME`] characters.
    LongName,
    /// There is a character in the name that nobody can see.
    HiddenCharacter,
    /// Another queue has this name, whatever letters are large in it.
    SameName,
    /// The number of downloads at once is out of
    /// [`crate::settings::DOWNLOADS_AT_ONCE`].
    AtOnce,
    /// There are [`MAX_QUEUES`] already.
    TooMany,
}

impl std::fmt::Display for QueueProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoName => f.write_str("a queue needs a name"),
            Self::LongName => write!(
                f,
                "the name of a queue can have no more than {MAX_QUEUE_NAME} characters"
            ),
            Self::HiddenCharacter => {
                f.write_str("there is a character in this name that can't be seen")
            }
            Self::SameName => f.write_str("there is a queue with this name already"),
            Self::AtOnce => write!(
                f,
                "a queue runs between {} and {} downloads at once",
                DOWNLOADS_AT_ONCE.start(),
                DOWNLOADS_AT_ONCE.end()
            ),
            Self::TooMany => write!(f, "there can be no more than {MAX_QUEUES} queues"),
        }
    }
}

type Answer<T> = oneshot::Sender<Result<T, CoreError>>;

/// What an app asks about the queues.
pub(crate) enum QueueCommand {
    List(oneshot::Sender<Arc<[Queue]>>),
    Add(String, u32, Answer<QueueId>),
    Change(QueueId, QueueChange, Answer<()>),
    Delete(QueueId, Answer<()>),
    /// `true` stops it.
    Stop(QueueId, bool, Answer<()>),
    Move(Vec<JobId>, QueueId, Answer<()>),
}

/// The queues as they are now. See [above](crate#queues).
impl CoreHandle {
    /// All queues: the main one, and then those of the user, the oldest first.
    /// [`crate::CoreEvent::Queues`] tells when one of them has changed.
    pub async fn queues(&self) -> Result<Arc<[Queue]>, CoreError> {
        self.ask(|r| Command::Queue(QueueCommand::List(r))).await
    }

    /// Makes a queue that runs, with room for `at_once` downloads.
    ///
    /// The name is kept without the spaces around it. It has 1 to
    /// [`MAX_QUEUE_NAME`] characters, none that nobody can see, and no other
    /// queue has it, whatever letters are large. `at_once` is within
    /// [`crate::settings::DOWNLOADS_AT_ONCE`], and there are [`MAX_QUEUES`] at
    /// the most, with the main one. If not, this fails with
    /// [`CoreError::InvalidQueue`].
    ///
    /// Here and in the other calls about queues, nothing has changed if they
    /// fail. That is so for [`CoreError::Store`] too: it could not be saved.
    pub async fn add_queue(&self, name: &str, at_once: u32) -> Result<QueueId, CoreError> {
        let name = name.to_owned();
        self.ask(|r| Command::Queue(QueueCommand::Add(name, at_once, r)))
            .await?
    }

    /// Gives a queue another name, another number of downloads at once, or
    /// both, by the rules of [`CoreHandle::add_queue`]. With a larger number
    /// more start right away. With a smaller one nothing is stopped that runs.
    ///
    /// [`CoreError::NotAllowed`] for the main queue: it has no name to change,
    /// and its number is a setting ([`crate::Change::DownloadsAtOnce`]).
    pub async fn change_queue(&self, id: QueueId, change: QueueChange) -> Result<(), CoreError> {
        self.ask(|r| Command::Queue(QueueCommand::Change(id, change, r)))
            .await?
    }

    /// Deletes a queue. Its downloads go to the main one, each as if it had
    /// been moved there ([`CoreHandle::move_to_queue`]). The main one itself
    /// can't be deleted ([`CoreError::NotAllowed`]).
    pub async fn delete_queue(&self, id: QueueId) -> Result<(), CoreError> {
        self.ask(|r| Command::Queue(QueueCommand::Delete(id, r)))
            .await?
    }

    /// Stops a queue: it starts no more downloads until
    /// [`CoreHandle::start_queue`], also after a restart. Nothing for one that
    /// is stopped already.
    ///
    /// This does not pause what runs: those downloads go on to their end, and
    /// one that is interrupted on the way, by a network that was gone for
    /// example, still goes on by itself. But one that is paused, has failed or
    /// asks for a choice waits with the others when it is put in the queue
    /// again, and so does every one after a restart of the app. What waits
    /// stays [`crate::JobState::Queued`] and keeps its place.
    /// [`CoreHandle::start_now`] starts a download all the same;
    /// [`CoreHandle::resume`] only puts it back in the queue.
    pub async fn stop_queue(&self, id: QueueId) -> Result<(), CoreError> {
        self.ask(|r| Command::Queue(QueueCommand::Stop(id, true, r)))
            .await?
    }

    /// Lets a stopped queue go on, in the order of its list. Nothing for one
    /// that runs.
    pub async fn start_queue(&self, id: QueueId) -> Result<(), CoreError> {
        self.ask(|r| Command::Queue(QueueCommand::Stop(id, false, r)))
            .await?
    }

    /// Moves downloads to a queue, in whatever state they are. There they have
    /// the place that they have in the list, before what was added after them.
    ///
    /// One that runs is not interrupted. It takes one of the places there,
    /// also if there are too many then, and nothing else starts in that queue
    /// until there is room again. In a stopped queue it goes on to its end.
    ///
    /// All of them are moved or none: [`CoreError::NoSuchJob`] if one is not
    /// in the list any more, [`CoreError::NoSuchQueue`] if there is no such
    /// queue.
    pub async fn move_to_queue(&self, jobs: Vec<JobId>, queue: QueueId) -> Result<(), CoreError> {
        self.ask(|r| Command::Queue(QueueCommand::Move(jobs, queue, r)))
            .await?
    }
}

/// The queues that there are.
pub(crate) struct Queues {
    main_is_stopped: bool,
    /// Those of the user, the oldest first.
    others: Vec<QueueRecord>,
    /// What the UIs were told last.
    told: Arc<[Queue]>,
}

impl Queues {
    pub(crate) async fn load(store: &Store, max_active: usize) -> Result<Self, StoreError> {
        let main_is_stopped = match store.setting(MAIN_IS_STOPPED).await {
            Ok(value) => value.as_deref() == Some("true"),
            // One that can't be read is no reason to hold up anything.
            Err(StoreError::Corrupt(_)) => false,
            Err(e) => return Err(e),
        };
        let mut queues = Self {
            main_is_stopped,
            others: store.load_queues().await?,
            told: Arc::default(),
        };
        queues.told = queues.list(max_active);
        Ok(queues)
    }

    /// Puts a job whose queue isn't there into the main one.
    pub(crate) fn adopt(&self, rec: &mut JobRecord) {
        if !self.has(rec.queue) {
            rec.queue = QueueId::MAIN;
        }
    }

    pub(crate) fn has(&self, id: QueueId) -> bool {
        id.is_main() || self.other(id).is_some()
    }

    /// The queue for a new job.
    pub(crate) fn wanted(&self, queue: Option<QueueId>) -> Result<QueueId, CoreError> {
        let id = queue.unwrap_or_default();
        match self.has(id) {
            true => Ok(id),
            false => Err(CoreError::NoSuchQueue(id)),
        }
    }

    pub(crate) fn is_stopped(&self, id: QueueId) -> bool {
        match self.other(id) {
            Some(queue) => queue.is_stopped,
            None => self.main_is_stopped,
        }
    }

    /// `max_active` is that of the main queue.
    pub(crate) fn at_once(&self, id: QueueId, max_active: usize) -> usize {
        match self.other(id) {
            // What another program has written can be anything.
            Some(queue) => {
                let (least, most) = (*DOWNLOADS_AT_ONCE.start(), *DOWNLOADS_AT_ONCE.end());
                usize::try_from(queue.at_once.clamp(least, most)).unwrap_or(max_active)
            }
            None => max_active,
        }
    }

    /// `max_active` is that of the main queue.
    pub(crate) fn list(&self, max_active: usize) -> Arc<[Queue]> {
        let queue = |id, name: &str| Queue {
            id,
            name: name.to_owned(),
            at_once: u32::try_from(self.at_once(id, max_active)).unwrap_or(u32::MAX),
            is_stopped: self.is_stopped(id),
        };
        let others = self.others.iter().map(|other| queue(other.id, &other.name));
        [queue(QueueId::MAIN, "")]
            .into_iter()
            .chain(others)
            .collect()
    }

    /// All of them, if anything is another than when this was asked last.
    pub(crate) fn news(&mut self, max_active: usize) -> Option<Arc<[Queue]>> {
        let now = self.list(max_active);
        let is_new = now != self.told;
        self.told = now;
        is_new.then(|| self.told.clone())
    }

    // Each of the following is saved before it counts.

    pub(crate) async fn add(
        &mut self,
        store: &Store,
        name: &str,
        at_once: u32,
    ) -> Result<QueueId, CoreError> {
        let name = self.name_for(None, name)?;
        check_at_once(at_once)?;
        if self.others.len() + 1 >= MAX_QUEUES {
            return Err(QueueProblem::TooMany.into());
        }
        let queue = QueueRecord::new(name, at_once);
        store.save_queue(queue.clone()).await?;
        let id = queue.id;
        self.others.push(queue);
        Ok(id)
    }

    pub(crate) async fn change(
        &mut self,
        store: &Store,
        id: QueueId,
        change: QueueChange,
    ) -> Result<(), CoreError> {
        const MAIN: &str = "the main queue can't be renamed, and its number is a setting";
        let mut queue = self.changeable(id, MAIN)?;
        if let Some(name) = change.name {
            queue.name = self.name_for(Some(id), &name)?;
        }
        if let Some(at_once) = change.at_once {
            check_at_once(at_once)?;
            queue.at_once = at_once;
        }
        self.replace(store, queue).await
    }

    /// With this its jobs are in the main queue in the database, and still have
    /// to go there in memory.
    pub(crate) async fn delete(&mut self, store: &Store, id: QueueId) -> Result<(), CoreError> {
        self.changeable(id, "the main queue can't be deleted")?;
        store.delete_queue(id).await?;
        self.others.retain(|queue| queue.id != id);
        Ok(())
    }

    /// Stops a queue or starts it. Answers whether that is new.
    pub(crate) async fn stop(
        &mut self,
        store: &Store,
        id: QueueId,
        is_stopped: bool,
    ) -> Result<bool, CoreError> {
        if !self.has(id) {
            return Err(CoreError::NoSuchQueue(id));
        }
        if self.is_stopped(id) == is_stopped {
            return Ok(false);
        }
        if let Some(queue) = self.other(id).cloned() {
            let queue = QueueRecord {
                is_stopped,
                ..queue
            };
            self.replace(store, queue).await?;
        } else {
            let value = is_stopped.to_string();
            store.set_setting(MAIN_IS_STOPPED, &value).await?;
            self.main_is_stopped = is_stopped;
        }
        Ok(true)
    }

    fn other(&self, id: QueueId) -> Option<&QueueRecord> {
        self.others.iter().find(|queue| queue.id == id)
    }

    /// One of the user's, to be changed. `why` is said of the main one.
    fn changeable(&self, id: QueueId, why: &'static str) -> Result<QueueRecord, CoreError> {
        if id.is_main() {
            return Err(CoreError::NotAllowed(why));
        }
        self.other(id).cloned().ok_or(CoreError::NoSuchQueue(id))
    }

    /// The name as it is kept for the queue `id`, or for a new one, if it can
    /// have it.
    fn name_for(&self, id: Option<QueueId>, text: &str) -> Result<String, QueueProblem> {
        let name = name::read(text)?;
        let mut others = self.others.iter().filter(|queue| Some(queue.id) != id);
        match others.any(|queue| name::is_same(&queue.name, &name)) {
            true => Err(QueueProblem::SameName),
            false => Ok(name),
        }
    }

    async fn replace(&mut self, store: &Store, queue: QueueRecord) -> Result<(), CoreError> {
        let is_it = |other: &&mut QueueRecord| other.id == queue.id;
        if let Some(old) = self.others.iter_mut().find(is_it)
            && *old != queue
        {
            store.save_queue(queue.clone()).await?;
            *old = queue;
        }
        Ok(())
    }
}

fn check_at_once(number: u32) -> Result<(), QueueProblem> {
    match DOWNLOADS_AT_ONCE.contains(&number) {
        true => Ok(()),
        false => Err(QueueProblem::AtOnce),
    }
}
