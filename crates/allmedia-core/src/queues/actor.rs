//! What the actor does about the queues. The rules are in [`crate::queues`].

use std::collections::HashMap;

use allmedia_store::JobId;
use tracing::info;

use super::{Actor, Entry};
use crate::{
    CoreError, CoreEvent, QueueId,
    queues::{QueueCommand, Queues},
};

/// Counts the waiting jobs of each queue while somebody goes through the list.
#[derive(Default)]
pub(super) struct Places(HashMap<QueueId, usize>);

impl Places {
    /// See [`crate::JobDetails::queue_position`]. For each job once, in the
    /// order of the list.
    pub(super) fn next(&mut self, entry: &Entry) -> Option<usize> {
        entry.is_waiting().then(|| {
            let place = self.0.entry(entry.rec.queue).or_default();
            *place += 1;
            *place
        })
    }
}

impl Entry {
    /// It runs, and nobody has told it to pause.
    pub(super) fn goes_on(&self) -> bool {
        self.run.as_ref().is_some_and(|run| !run.pause_requested)
    }

    /// The same for its place in the queue, which takes none while it is only
    /// read. So that is not the start of a download which goes on to its end
    /// in a stopped queue.
    fn has_place(&self) -> bool {
        self.goes_on() && !self.is_reading()
    }
}

impl Queues {
    /// Whether the queue of a job keeps it from starting, or would if the job
    /// were waiting: it is stopped, and nothing says that this one goes on.
    pub(super) fn holds(&self, entry: &Entry) -> bool {
        self.is_stopped(entry.rec.queue) && !entry.meta.start_now && !entry.is_to_end
    }
}

impl Actor {
    pub(super) async fn queue_command(&mut self, command: QueueCommand) {
        let store = &self.store;
        match command {
            QueueCommand::List(reply) => {
                let _ = reply.send(self.queues.list(self.max_active));
            }
            QueueCommand::Add(name, at_once, reply) => {
                let added = self.queues.add(store, &name, at_once).await;
                self.queues_changed().await;
                let _ = reply.send(added);
            }
            QueueCommand::Change(id, change, reply) => {
                let changed = self.queues.change(store, id, change).await;
                self.queues_changed().await;
                let _ = reply.send(changed);
            }
            QueueCommand::Delete(id, reply) => {
                let deleted = self.delete_queue(id).await;
                self.queues_changed().await;
                let _ = reply.send(deleted);
            }
            QueueCommand::Stop(id, is_stopped, reply) => {
                let done = self.stop_queue(id, is_stopped).await;
                self.queues_changed().await;
                let _ = reply.send(done);
            }
            QueueCommand::Move(jobs, queue, reply) => {
                let moved = self.move_to_queue(jobs, queue).await;
                self.queues_changed().await;
                let _ = reply.send(moved);
            }
        }
    }

    /// Tells the UIs of the queues, if anything about them is another than they
    /// were told.
    pub(super) fn tell_queues(&mut self) {
        if let Some(queues) = self.queues.news(self.max_active) {
            self.emit(CoreEvent::Queues(queues));
        }
    }

    /// Starts what can start now. The UIs hear of the queues first, and of the
    /// new places of the jobs before the user has the answer, if they are few.
    async fn queues_changed(&mut self) {
        self.tell_queues();
        self.schedule().await;
        self.announce_queue();
    }

    async fn delete_queue(&mut self, id: QueueId) -> Result<(), CoreError> {
        self.queues.delete(&self.store, id).await?;
        // Also those that are on their way out of the list.
        let its_own = self.jobs.values().filter(|e| e.rec.queue == id);
        let jobs: Vec<JobId> = its_own.map(|e| e.rec.id).collect();
        info!(%id, jobs = jobs.len(), "a queue is deleted; its jobs go to the main one");
        self.put_into(&jobs, QueueId::MAIN);
        Ok(())
    }

    async fn stop_queue(&mut self, id: QueueId, is_stopped: bool) -> Result<(), CoreError> {
        if self.queues.stop(&self.store, id, is_stopped).await? {
            info!(%id, is_stopped, "a queue is stopped or started");
            for entry in self.jobs.values_mut().filter(|e| e.rec.queue == id) {
                entry.is_to_end = is_stopped && entry.has_place();
            }
        }
        Ok(())
    }

    async fn move_to_queue(&mut self, jobs: Vec<JobId>, queue: QueueId) -> Result<(), CoreError> {
        self.queues.wanted(Some(queue))?;
        let mut moving = Vec::with_capacity(jobs.len());
        for id in jobs {
            if self.visible_mut(id)?.rec.queue != queue {
                moving.push(id);
            }
        }
        if !moving.is_empty() {
            self.store.set_queue(moving.clone(), queue).await?;
            self.put_into(&moving, queue);
        }
        Ok(())
    }

    fn put_into(&mut self, jobs: &[JobId], queue: QueueId) {
        let is_stopped = self.queues.is_stopped(queue);
        for id in jobs {
            if let Some(entry) = self.jobs.get_mut(id) {
                entry.rec.queue = queue;
                entry.is_to_end = is_stopped && entry.has_place();
            }
        }
    }

    /// How many places of each queue are taken.
    pub(super) fn taken_places(&self) -> HashMap<QueueId, usize> {
        let mut taken = HashMap::new();
        let has_one = |e: &&Entry| e.run.is_some() && !e.is_reading();
        for entry in self.jobs.values().filter(has_one) {
            *taken.entry(entry.rec.queue).or_default() += 1;
        }
        taken
    }

    /// Whether a job would start now if there were a place for it: it waits,
    /// and neither for its time nor in a queue that is stopped. It may have to
    /// be read before that.
    pub(super) fn is_ready(&self, entry: &Entry) -> bool {
        entry.is_waiting()
            && entry.run.is_none()
            && !self.queues.holds(entry)
            && entry.scheduled(&self.timetable).is_none()
    }

    /// Whether this job may start now, when so many places are `taken`. Whatever
    /// keeps a job from starting belongs here or in [`Actor::is_ready`], but for
    /// what keeps all of them, which is asked once ([`Actor::schedule`]).
    ///
    /// One that the user has started by hand needs no place.
    pub(super) fn may_start(&self, entry: &Entry, taken: &HashMap<QueueId, usize>) -> bool {
        let queue = entry.rec.queue;
        let has_room = || {
            let taken = taken.get(&queue).copied().unwrap_or_default();
            taken < self.queues.at_once(queue, self.max_active)
        };
        self.is_ready(entry)
            && !entry.is_to_read(&self.timetable)
            && (entry.meta.start_now || has_room())
    }
}

#[cfg(test)]
#[path = "actor_tests.rs"]
mod tests;
