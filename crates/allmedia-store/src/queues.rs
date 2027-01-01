//! The queues of the user, and which job is in which. The main queue has no row
//! here: it always exists, and what can be set about it is a setting.

use rusqlite::{params, types::ValueRef};

use crate::{JobId, QueueId, Store, StoreError, now_ms};

/// A queue as stored on disk. The store has no rules for what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRecord {
    pub id: QueueId,
    pub name: String,
    /// How many of its jobs run at once.
    pub at_once: u32,
    /// Whether it starts nothing.
    pub is_stopped: bool,
    /// Unix milliseconds.
    pub created_at: i64,
}

impl QueueRecord {
    /// A new queue that runs.
    pub fn new(name: impl Into<String>, at_once: u32) -> Self {
        Self {
            id: QueueId::new_id(),
            name: name.into(),
            at_once,
            is_stopped: false,
            created_at: now_ms(),
        }
    }
}

pub(crate) const ALL: &str =
    "SELECT id, name, at_once, is_stopped, created_at FROM queues ORDER BY created_at, id";

pub(crate) const SAVE: &str = "INSERT INTO queues (id, name, at_once, is_stopped, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5)
     ON CONFLICT (id) DO UPDATE SET name = excluded.name, at_once = excluded.at_once,
        is_stopped = excluded.is_stopped";

/// What the column of a job says of its queue: nothing for the main one.
pub(crate) fn to_column(queue: QueueId) -> Option<String> {
    (!queue.is_main()).then(|| queue.to_string())
}

/// What is no id names no queue, so the job is in the main one. A job is worth
/// more than its place.
pub(crate) fn from_column(value: ValueRef<'_>) -> QueueId {
    value
        .as_str()
        .ok()
        .and_then(|id| id.parse().ok())
        .unwrap_or_default()
}

impl Store {
    /// The queues of the user, oldest first. A row that can't be read is left
    /// out, and its jobs are in a queue that doesn't exist. So is one with the id
    /// of the main queue, which there is only once.
    pub async fn load_queues(&self) -> Result<Vec<QueueRecord>, StoreError> {
        self.db
            .call(|c| {
                let mut stmt = c.prepare(ALL)?;
                let mut rows = stmt.query([])?;
                let mut queues = Vec::new();
                while let Some(row) = rows.next()? {
                    let read = || {
                        let id = row.get::<_, String>(0).ok()?.parse().ok()?;
                        Some(QueueRecord {
                            id,
                            name: row.get(1).ok()?,
                            at_once: row.get(2).ok()?,
                            is_stopped: row.get(3).ok()?,
                            created_at: row.get(4).ok()?,
                        })
                    };
                    queues.extend(read().filter(|queue| !queue.id.is_main()));
                }
                Ok(queues)
            })
            .await
    }

    /// Writes a queue down, a new one or one that has changed.
    pub async fn save_queue(&self, queue: QueueRecord) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    SAVE,
                    params![
                        queue.id.to_string(),
                        queue.name,
                        queue.at_once,
                        queue.is_stopped,
                        queue.created_at,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Deletes a queue. Its jobs are in the main one with that: either both is
    /// written or nothing.
    pub async fn delete_queue(&self, id: QueueId) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                let tx = c.transaction()?;
                tx.execute(
                    "UPDATE jobs SET queue = NULL, updated_at = ?2 WHERE queue = ?1",
                    params![id.to_string(), now_ms()],
                )?;
                tx.execute("DELETE FROM queues WHERE id = ?1", [id.to_string()])?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Records another queue for these jobs: for all of them, or for none if it
    /// fails.
    pub async fn set_queue(&self, jobs: Vec<JobId>, queue: QueueId) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                let tx = c.transaction()?;
                {
                    let mut stmt =
                        tx.prepare("UPDATE jobs SET queue = ?2, updated_at = ?3 WHERE id = ?1")?;
                    let (queue, now) = (to_column(queue), now_ms());
                    for job in jobs {
                        stmt.execute(params![job.to_string(), queue, now])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }
}
