//! A number of connections that several fetches share.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The most requests that may be open at the same time, for everything that
/// holds a clone.
///
/// The parts of one download, such as its picture and its sound, get clones
/// of one in [`FetchOptions::connections`](crate::FetchOptions::connections).
/// They get their turns in the order they asked, so a part that needs fewer
/// leaves the others more. Only a stream's keys are asked for beside them:
/// see [`FetchOptions::parallel`](crate::FetchOptions::parallel).
#[derive(Debug, Clone)]
pub struct Connections {
    free: Arc<Semaphore>,
    most: usize,
}

/// Connections that are in use. They are given back when this is dropped.
#[derive(Debug)]
#[must_use = "dropping it gives the connections back"]
pub struct Taken {
    // `None` never happens: nobody closes the semaphore.
    _held: Option<OwnedSemaphorePermit>,
}

impl Connections {
    /// `most` connections, and at least one.
    pub fn new(most: usize) -> Self {
        let most = most.clamp(1, Semaphore::MAX_PERMITS.min(u32::MAX as usize));
        Self {
            free: Arc::new(Semaphore::new(most)),
            most,
        }
    }

    /// How many there are, taken or not.
    pub fn most(&self) -> usize {
        self.most
    }

    /// Waits for `count` of them. More than there are counts as all of them,
    /// and none as one.
    pub async fn take(&self, count: usize) -> Taken {
        let count = count.clamp(1, self.most) as u32;
        let free = Arc::clone(&self.free);
        Taken {
            _held: free.acquire_many_owned(count).await.ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn clones_share_the_connections_and_nobody_gets_more_than_there_are() {
        let all = Connections::new(3);
        let other = all.clone();
        let two = all.take(2).await;
        let one = other.take(1).await;
        assert_eq!(all.free.available_permits(), 0);
        drop(one);
        assert_eq!(other.free.available_permits(), 1);
        drop(two);
        // Everything, when more is asked for than there is.
        let every = all.take(9).await;
        assert_eq!(other.free.available_permits(), 0);
        drop(every);
        assert_eq!(Connections::new(0).most(), 1);
        drop(Connections::new(0).take(0).await);
    }
}
